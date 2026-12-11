//! Fast Notes — notas rápidas em Rust puro falando Wayland diretamente.
//! Renderização por software (wl_shm, CPU só quando algo muda), texto via
//! cosmic-text, acentos/dead keys via xkbcommon compose, auto-save após pausa,
//! Markdown renderizado ao vivo, várias abas.

mod agenda;
mod canvas;
mod draw;
mod img;
mod md;
mod store;
mod undo;

use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::io::{Read, Write};
use std::os::fd::OwnedFd;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use cosmic_text::{
    PhysicalGlyph, Renderer, render_decoration,
    Action, Attrs, AttrsList, Buffer, Change, Cursor, Edit, Editor, Ellipsize, Family, FontSystem, Metrics,
    Motion, Selection, Shaping, Style, SwashCache, UnderlineStyle, Weight, Wrap,
};
use smithay_client_toolkit::{
    activation::{ActivationHandler, ActivationState, RequestData},
    compositor::{CompositorHandler, CompositorState, FrameCallbackData, Region},
    data_device_manager::{
        DataDeviceManagerState, WritePipe,
        data_device::{DataDevice, DataDeviceHandler},
        data_offer::{DataOfferHandler, DragOffer},
        data_source::{CopyPasteSource, DataSourceHandler},
    },
    delegate_registry,
    output::{OutputHandler, OutputState},
    primary_selection::{
        PrimarySelectionManagerState,
        device::{PrimarySelectionDevice, PrimarySelectionDeviceHandler},
        selection::{PrimarySelectionSource, PrimarySelectionSourceHandler},
    },
    reexports::calloop::{
        EventLoop, Interest, LoopHandle, Mode, PostAction, RegistrationToken, channel,
        generic::Generic,
        timer::{TimeoutAction, Timer},
    },
    reexports::calloop_wayland_source::WaylandSource,
    registry::{ProvidesRegistryState, RegistryState},
    registry_handlers,
    seat::{
        Capability, SeatHandler, SeatState,
        keyboard::{KeyEvent, KeyboardHandler, Keysym, Modifiers, RawModifiers},
        pointer::{CursorIcon, PointerEvent, PointerEventKind, PointerHandler, ThemeSpec, ThemedPointer},
    },
    shell::{
        WaylandSurface,
        xdg::{
            XdgShell,
            window::{DecorationMode, Window, WindowConfigure, WindowDecorations, WindowHandler},
        },
    },
    shm::{Shm, ShmHandler, slot::SlotPool},
};
use wayland_client::{
    Connection, QueueHandle,
    globals::registry_queue_init,
    protocol::{
        wl_data_device::WlDataDevice, wl_data_device_manager::DndAction, wl_data_source::WlDataSource,
        wl_keyboard, wl_output, wl_pointer, wl_seat, wl_shm, wl_surface,
    },
};
use wayland_client::protocol::wl_surface::WlSurface;
use wayland_protocols::wp::primary_selection::zv1::client::{
    zwp_primary_selection_device_v1::ZwpPrimarySelectionDeviceV1,
    zwp_primary_selection_source_v1::ZwpPrimarySelectionSourceV1,
};
use xkbcommon::xkb;

use canvas::{Canvas, Color, Rect, rgb, rgba};
use img::ImageCache;
use md::Block;
use store::{NoteMeta, State, Store};
use undo::Undo;

static START: OnceLock<Instant> = OnceLock::new();

const APP_ID: &str = "io.github.tevoetals.fastnotes";
const AUTOSAVE_MS: u64 = 1500;
const BLINK_MS: u64 = 500;
const BLINK_FOR_SECS: u64 = 5;
const ZOOM_DEFAULT: i32 = 16;
const ZOOM_MIN: i32 = 10;
const ZOOM_MAX: i32 = 40;
const MIMES: [&str; 5] = ["text/plain;charset=utf-8", "UTF8_STRING", "text/plain", "TEXT", "STRING"];
// =====================================================================
// Sistema de tamanhos (ver README, "Sistema de espaçamento e tipografia").
// Grade de 4 px; espaços em múltiplos de 8; escala tipográfica 1.25 (terça
// maior); corpo com entrelinha 1.5 e títulos 1.25; medida máxima ~38 em
// (≈ 70 caracteres); alvos de clique ≥ 24 px (WCAG 2.5.8), 32 px no cabeçalho.
// =====================================================================
const SP1: f32 = 4.0;
const SP2: f32 = 8.0;
const SP3: f32 = 12.0;
const SP4: f32 = 16.0;
const SP6: f32 = 24.0;
const SP8: f32 = 32.0;
/// Escala tipográfica: 1.25^k arredondado (H1 2.0, H2 1.5625, H3 1.25).
const HEADING_SCALE: [f32; 6] = [2.0, 1.5625, 1.25, 1.0, 1.0, 1.0];
const BODY_LEADING: f32 = 1.5;
/// Quebra curta (Shift+Enter, `\` no fim da linha): a linha perde 0.25 em de
/// altura (entrelinha 1.5 → 1.25). Como o cosmic-text centra o texto na caixa
/// da linha, os glifos dessa linha são desenhados 0.125 em mais para baixo,
/// para que só a distância até a linha seguinte diminua.
const TIGHT_CUT: f32 = 0.45;
/// Célula de tabela: 12×6 px em 16 px (0.75 em × 0.375 em).
const CELL_PAD_X: f32 = 0.75;
const CELL_PAD_Y: f32 = 0.375;
const CELL_MIN_W: f32 = 3.0;
const HEADING_LEADING: f32 = 1.25;
const UI_LEADING: f32 = 1.35;
/// Página mais estreita permitida ao arrastar a borda (em).
const PAGE_MIN_EM: f32 = 20.0;
const PAGE_MAX_EM: f32 = 160.0;
/// Espaço entre páginas lado a lado (em).
const PAGE_GAP_EM: f32 = 2.5;
const HEADER_H: f32 = 48.0;
const FOOTER_H: f32 = 32.0;
const BUTTON: f32 = 32.0;
const ICON_HALF: f32 = 8.0;
const STROKE: f32 = 2.0;
const TAB_H: f32 = 32.0;
const TAB_MIN_W: f32 = 48.0;
const TAB_MAX_W: f32 = 240.0;
const TAB_PAD: f32 = 12.0;
const TAB_CLOSE: f32 = 20.0;
const RADIUS_SM: f32 = 6.0;
const RADIUS: f32 = 8.0;
const RADIUS_LG: f32 = 12.0;
const TEXT_MARGIN_X: f32 = SP8;
const TEXT_MARGIN_TOP: f32 = 24.0;
const PANEL_W: f32 = 384.0;
const SEARCH_H: f32 = 40.0;
const ROW_H: f32 = 48.0;
const MENU_W: f32 = 256.0;
const MENU_ROW_H: f32 = 32.0;
const WHEEL_R: f32 = 64.0;
const UI_FONT: f32 = 13.0;
const UI_FONT_SM: f32 = 12.0;
const UI_FONT_XS: f32 = 11.0;

fn body_lh(font_px: f32) -> f32 {
    (font_px * BODY_LEADING).round()
}

fn heading_lh(font_px: f32) -> f32 {
    (font_px * HEADING_LEADING).round()
}

/// Deslocamento (px) para baixo dos glifos de cada linha com quebra curta;
/// a altura da linha é a normal menos o dobro disso.
fn compute_shifts(lines: &[md::LineInfo], font_px: f32) -> Vec<i32> {
    let cut = (font_px * TIGHT_CUT).round();
    lines
        .iter()
        .map(|l| {
            if !l.hard_break
                || matches!(l.block, Block::Table | Block::TableSep | Block::Space | Block::Image | Block::ColStart | Block::ColSep | Block::ColEnd | Block::Fence | Block::Code | Block::Draw)
            {
                return 0;
            }
            let (fs, lh) = match l.block {
                Block::Heading(n) => {
                    let fs = (font_px * HEADING_SCALE[(n as usize - 1).min(5)]).round();
                    (fs, heading_lh(fs))
                }
                _ => (font_px, body_lh(font_px)),
            };
            let c = cut.min(lh - fs.round()).max(0.0);
            (c / 2.0).round() as i32
        })
        .collect()
}

/// Inter ativa? (senão, Noto Sans e sem tracking)
static INTER: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Tracking recomendado pelo autor da Inter (métricas dinâmicas):
/// `a + b·e^(c·tamanho)`, em em (unidade do `letter_spacing` do cosmic-text).
/// Zero com outras fontes.
fn tracking(size_px: f32) -> f32 {
    if !INTER.load(std::sync::atomic::Ordering::Relaxed) {
        return 0.0;
    }
    let em = -0.0223 + 0.185 * (-0.1745 * size_px).exp();
    (em * 10000.0).round() / 10000.0
}

/// Menu `/`: (rótulo, chave, palavras para busca).
const SLASH_ITEMS: [(&str, &str, &str); 21] = [
    ("Título 1", "h1", "titulo heading h1"),
    ("Título 2", "h2", "titulo heading h2"),
    ("Título 3", "h3", "titulo heading h3"),
    ("Texto normal", "p", "texto paragrafo normal"),
    ("Lista", "ul", "lista pontos bullet"),
    ("Lista numerada", "ol", "lista numerada numeros"),
    ("Checkbox", "todo", "checkbox tarefa todo caixa"),
    ("Timer", "timer", "timer tempo cronometro pomodoro relogio"),
    ("Evento", "event", "evento data agenda lembrete alarme calendario"),
    ("Toggle", "toggle", "toggle dobra esconder recolher"),
    ("Citação", "quote", "citacao quote"),
    ("Divisor", "hr", "divisor linha separador"),
    ("Divisor da tela inteira", "hrfull", "divisor linha separador tela inteira master largura"),
    ("Página ao lado", "page", "pagina nova lado coluna horizontal"),
    ("Desenho", "draw", "desenho excalidraw quadro seta caixa circulo diagrama rabisco"),
    ("Tabela", "table", "tabela table"),
    ("2 colunas", "col2", "colunas 2 duas"),
    ("3 colunas", "col3", "colunas 3 tres"),
    ("4 colunas", "col4", "colunas 4 quatro"),
    ("Imagem", "image", "imagem foto figura image"),
    ("Bloco de código", "code", "codigo code bloco"),
];

/// Ações do menu do botão direito: (rótulo, atalho, chave, palavras de
/// busca, só com seleção).
const CTX_ITEMS: [(&str, &str, &str, &str, bool); 31] = [
    ("Copiar", "Ctrl+C", "copy", "copiar copy", true),
    ("Recortar", "Ctrl+X", "cut", "recortar cortar cut", true),
    ("Colar", "Ctrl+V", "paste", "colar paste", false),
    ("Selecionar tudo", "Ctrl+A", "all", "selecionar tudo todo all", false),
    ("Negrito", "Ctrl+B", "bold", "negrito bold forte", true),
    ("Itálico", "Ctrl+I", "italic", "italico italic enfase", true),
    ("Tachado", "Ctrl+Shift+S", "strike", "tachado riscado strike", true),
    ("Código", "Ctrl+E", "code", "codigo code mono", true),
    ("Link", "Ctrl+K", "link", "link url endereco", true),
    ("Cor…", "Ctrl+Shift+C", "color", "cor color colorir", true),
    ("Remover cor", "", "nocolor", "remover cor tirar limpar", true),
    ("MAIÚSCULAS", "", "upper", "maiusculas caixa alta upper", true),
    ("minúsculas", "", "lower", "minusculas caixa baixa lower", true),
    ("Primeira Maiúscula", "", "title", "primeira maiuscula titulo capitalizar", true),
    ("Título 1", "Ctrl+Shift+1", "h1", "titulo heading h1", false),
    ("Título 2", "Ctrl+Shift+2", "h2", "titulo heading h2", false),
    ("Título 3", "Ctrl+Shift+3", "h3", "titulo heading h3", false),
    ("Texto normal", "Ctrl+Shift+0", "p", "texto normal paragrafo", false),
    ("Lista", "Ctrl+Shift+8", "ul", "lista pontos bullet", false),
    ("Lista numerada", "Ctrl+Shift+7", "ol", "lista numerada numeros", false),
    ("Tarefa", "Ctrl+Shift+9", "todo", "tarefa checkbox todo caixa", false),
    ("Iniciar/pausar timer", "", "timer", "timer tempo cronometro pomodoro iniciar pausar", false),
    ("Evento com data", "", "event", "evento data agenda lembrete alarme calendario", false),
    ("Citação", "Ctrl+Shift+Q", "quote", "citacao quote", false),
    ("Duplicar linha", "Ctrl+D", "dup", "duplicar linha copiar", false),
    ("Apagar linha", "Ctrl+Shift+K", "delline", "apagar linha excluir deletar", false),
    ("Emoji", "Ctrl+.", "emoji", "emoji carinha", false),
    ("Divisor da tela inteira", "Ctrl+-", "hrfull", "divisor regua linha tela inteira", false),
    ("Página ao lado", "Ctrl+Alt+N", "page", "pagina nova lado", false),
    ("Desenho", "", "draw", "desenho excalidraw quadro seta caixa circulo diagrama", false),
    ("Fundo da nota…", "Ctrl+Shift+B", "bg", "fundo cor plano background transparente nota", false),
];

/// Menu do botão direito: busca no topo, setas/mouse para escolher.
struct Ctx {
    x: i32,
    y: i32,
    query: String,
    sel: usize,
    /// Primeira linha visível (a lista rola com as setas).
    top: usize,
    /// Havia seleção quando o menu abriu.
    has_sel: bool,
    /// Linhas desenhadas: (retângulo, índice em CTX_ITEMS).
    rows: Vec<(Rect, usize)>,
    panel: Rect,
}

struct Slash {
    line: usize,
    start: usize,
    sel: usize,
}

/// Roda de cores: matiz/saturação na roda, brilho na barra. Serve à cor do
/// texto (Ctrl+Shift+C) e ao fundo da nota (Ctrl+Shift+B, com opacidade).
struct Picker {
    h: f32,
    s: f32,
    v: f32,
    /// Opacidade (só no fundo da nota).
    a: f32,
    /// `true`: fundo da nota; `false`: cor da seleção.
    bg: bool,
    /// Hex sendo digitado (campo do hex com foco: clique nele ou `#`).
    typed: Option<String>,
    /// Texto do campo todo selecionado (digitar ou colar substitui).
    typed_all: bool,
    /// Campo do hex (clique para editar).
    hex_box: Rect,
    /// Controle sendo arrastado (a cor só muda clicando e arrastando).
    drag: Option<PickPart>,
    panel: Rect,
    center: (i32, i32),
    radius: i32,
    bar: Rect,
    alpha_bar: Rect,
    ok_btn: Rect,
    cancel_btn: Rect,
    /// Botão sob o mouse: 1 = OK, 2 = Cancelar.
    hot: u8,
}

#[derive(Clone, Copy, PartialEq)]
enum PickPart {
    Wheel,
    Bright,
    Alpha,
}

impl Picker {
    fn new(rgb: u32, a: f32, bg: bool) -> Picker {
        let (h, s, v) = rgb_to_hsv(rgb);
        Picker { h, s, v, a, bg, typed: None, typed_all: false, hex_box: Rect::default(), drag: None, panel: Rect::default(), center: (0, 0), radius: 1, bar: Rect::default(), alpha_bar: Rect::default(), ok_btn: Rect::default(), cancel_btn: Rect::default(), hot: 0 }
    }
    fn hex(&self) -> u32 {
        pk_hex(self.h, self.s, self.v)
    }
    /// Cor completa RRGGBBAA (para o fundo).
    fn rgba(&self) -> u32 {
        self.hex() << 8 | (self.a * 255.0).round().clamp(0.0, 255.0) as u32
    }
    /// Hex digitado, se válido: RRGGBB ou RRGGBBAA (`fff`/`ffff` curtos também).
    fn typed_rgba(&self) -> Option<u32> {
        let t = self.typed.as_deref()?;
        let full: String = match t.len() {
            3 | 4 => t.chars().flat_map(|c| [c, c]).collect(),
            6 | 8 => t.to_string(),
            _ => return None,
        };
        let v = u32::from_str_radix(&full, 16).ok()?;
        Some(if full.len() == 6 { v << 8 | 0xff } else { v })
    }
    /// Hex mostrado agora (sem `#`): o digitado ou o da roda.
    fn shown_hex(&self) -> String {
        if let Some(t) = &self.typed {
            return t.clone();
        }
        let aa = (self.a * 255.0).round() as u32;
        if self.bg && aa != 255 { format!("{:06x}{aa:02x}", self.hex()) } else { format!("{:06x}", self.hex()) }
    }
    /// Abre o campo com o hex atual todo selecionado.
    fn focus_hex(&mut self) {
        self.typed = Some(self.shown_hex());
        self.typed_all = true;
    }
    /// Põe no campo um hex vindo de fora (colado): aceita `#`, espaços,
    /// `0x` e nomes de cor. Devolve se ficou válido.
    fn set_typed(&mut self, text: &str) -> bool {
        let t = text.trim();
        let named = md::named_color(t);
        let t = t.trim_start_matches('#');
        let t = t.strip_prefix("0x").or_else(|| t.strip_prefix("0X")).unwrap_or(t);
        let hex: String = match named {
            Some(h) => format!("{h:06x}"),
            None => t.chars().filter(|c| !c.is_whitespace()).take_while(|c| c.is_ascii_hexdigit()).take(8).collect::<String>().to_ascii_lowercase(),
        };
        self.typed = Some(hex);
        self.typed_all = false;
        if let Some(v) = self.typed_rgba() {
            self.set_rgba(if self.bg { v } else { v | 0xff });
            true
        } else {
            false
        }
    }
    /// Põe a roda na cor RRGGBBAA.
    fn set_rgba(&mut self, c: u32) {
        (self.h, self.s, self.v) = rgb_to_hsv(c >> 8);
        self.a = (c & 0xff) as f32 / 255.0;
    }
}

fn pk_hex(h: f32, s: f32, v: f32) -> u32 {
    let (r, g, b) = hsv_to_rgb(h, s, v);
    (r as u32) << 16 | (g as u32) << 8 | b as u32
}

/// RRGGBBAA → cor do canvas.
fn color_of(c: u32) -> Color {
    rgba((c >> 24) as u8, (c >> 16) as u8, (c >> 8) as u8, c as u8)
}

/// Fundo claro e opaco o bastante para o texto branco sumir: tinta escura.
fn wants_dark_ink(c: u32) -> bool {
    let (r, g, b, a) = ((c >> 24) & 0xff, (c >> 16) & 0xff, (c >> 8) & 0xff, c & 0xff);
    let lum = (0.2126 * r as f32 + 0.7152 * g as f32 + 0.0722 * b as f32) / 255.0;
    a >= 0x80 && lum > 0.55
}

fn hsv_to_rgb(h: f32, s: f32, v: f32) -> (u8, u8, u8) {
    let c = v * s;
    let hp = (h / 60.0).rem_euclid(6.0);
    let x = c * (1.0 - ((hp % 2.0) - 1.0).abs());
    let (r, g, b) = match hp as i32 {
        0 => (c, x, 0.0),
        1 => (x, c, 0.0),
        2 => (0.0, c, x),
        3 => (0.0, x, c),
        4 => (x, 0.0, c),
        _ => (c, 0.0, x),
    };
    let m = v - c;
    let f = |t: f32| ((t + m) * 255.0).round().clamp(0.0, 255.0) as u8;
    (f(r), f(g), f(b))
}

fn rgb_to_hsv(rgb: u32) -> (f32, f32, f32) {
    let r = ((rgb >> 16) & 0xff) as f32 / 255.0;
    let g = ((rgb >> 8) & 0xff) as f32 / 255.0;
    let b = (rgb & 0xff) as f32 / 255.0;
    let max = r.max(g).max(b);
    let min = r.min(g).min(b);
    let d = max - min;
    let h = if d == 0.0 {
        0.0
    } else if max == r {
        60.0 * ((g - b) / d).rem_euclid(6.0)
    } else if max == g {
        60.0 * ((b - r) / d + 2.0)
    } else {
        60.0 * ((r - g) / d + 4.0)
    };
    (h, if max == 0.0 { 0.0 } else { d / max }, max)
}

const IMAGE_MIMES: [&str; 3] = ["image/png", "image/jpeg", "image/webp"];

#[derive(Clone, Copy)]
enum PasteKind {
    Text,
    Image,
    Uris,
}

const BTN_LEFT: u32 = 0x110;
const BTN_MIDDLE: u32 = 0x112;
const BTN_RIGHT: u32 = 0x111;

// ---------- tema: só preto e branco (branco com alpha para tons) ----------
const BLACK: Color = rgb(0, 0, 0);
const WHITE: Color = rgb(0xff, 0xff, 0xff);
const fn white(a: u8) -> Color {
    rgba(0xff, 0xff, 0xff, a)
}
const LINE: Color = white(0x1f);
const BORDER: Color = white(0x38);
const GRID: Color = white(0x3c);
/// Réguas de tabela: suave entre linhas, mais forte sob o cabeçalho.
const RULE_SOFT: Color = white(0x22);
const RULE_STRONG: Color = white(0x58);
const DIM: Color = white(0x8c);
const DIM2: Color = white(0x59);
const ICON: Color = white(0x99);
const MARKER: Color = white(0x55);
const SELECTION: Color = white(0x3a);
const ROW_SEL: Color = white(0x1f);
const HOVER: Color = white(0x14);
const TAB_ACTIVE: Color = white(0x1c);
const TRANSPARENT: Color = rgba(0, 0, 0, 0);
const ELLIPSIZE: Ellipsize = Ellipsize::End(cosmic_text::EllipsizeHeightLimit::Lines(1));

static SNAPSHOT: OnceLock<Option<std::ffi::OsString>> = OnceLock::new();

/// `FASTNOTES_PROFILE=1`: tempo médio de cada fase (ms), impresso a cada 30 quadros.
struct Prof {
    t: [f64; PROF_NAMES.len()],
    frames: u32,
}
const PROF_NAMES: [&str; 12] = ["cabeçalho", "shaping", "glifos", "decos+colunas", "rodapé", "painéis", "quadro", "snapshot", "entrada", "restyle", "derivados", "settle"];
const P_HEADER: usize = 0;
const P_SHAPE: usize = 1;
const P_GLYPHS: usize = 2;
const P_DECOS: usize = 3;
const P_FOOTER: usize = 4;
const P_PANELS: usize = 5;
const P_FRAME: usize = 6;
const P_SNAPSHOT: usize = 7;
const P_INPUT: usize = 8;
const P_RESTYLE: usize = 9;
const P_DERIVED: usize = 10;
const P_SETTLE: usize = 11;

impl Prof {
    fn new() -> Option<Prof> {
        std::env::var_os("FASTNOTES_PROFILE").map(|_| Prof { t: [0.0; PROF_NAMES.len()], frames: 0 })
    }
    fn add(&mut self, phase: usize, since: Instant) {
        self.t[phase] += since.elapsed().as_secs_f64() * 1000.0;
    }
    fn frame_done(&mut self) {
        self.frames += 1;
        if self.frames % 30 == 0 {
            // Média dos últimos 30 quadros (não acumulada: mostra o regime).
            let parts: Vec<String> = PROF_NAMES.iter().zip(self.t.iter()).map(|(k, v)| format!("{k} {:.2}", v / 30.0)).collect();
            eprintln!("[perfil] média por quadro (ms), quadros {}–{}: {}", self.frames - 29, self.frames, parts.join(" | "));
            self.t = [0.0; PROF_NAMES.len()];
        }
    }
}

/// Renderizador de texto: cada glifo é um blit da máscara já rasterizada
/// (cache do swash), em vez de um callback por pixel.
const LABEL_CACHE: usize = 192;
/// Meio espaço (`<br>`): metade de uma linha em branco.
const SPACE_LEADING: f32 = 0.75;
const GLYPH_COLS: usize = 10;
const GLYPH_ROWS: usize = 6;
const GLYPH_CELL: f32 = 40.0;

/// Item dos seletores de emoji e de símbolos.
struct GlyphEntry {
    text: &'static str,
    group: u8,
    name: &'static str,
    /// Nome + palavras-chave (pt/en), em minúsculas e sem acentos, para busca.
    keys: String,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum GlyphKind {
    Emoji,
    Symbol,
}

static EMOJI_TSV: &str = include_str!("emoji.tsv");
static SYMBOLS_TSV: &str = include_str!("symbols.tsv");
static EMOJI: OnceLock<Vec<GlyphEntry>> = OnceLock::new();
static SYMBOLS: OnceLock<Vec<GlyphEntry>> = OnceLock::new();
const EMOJI_GROUPS: [&str; 10] = ["Sorrisos e emoção", "Pessoas e corpo", "Componente", "Animais e natureza", "Comida e bebida", "Viagem e lugares", "Atividades", "Objetos", "Símbolos", "Bandeiras"];
const SYMBOL_GROUPS: [&str; 8] = ["Setas", "Marcas", "Formas", "Matemática", "Moedas", "Pontuação", "Caixas", "Diversos"];

/// "primeira maiúscula": cada palavra com a inicial maiúscula e o resto minúsculo.
fn title_case(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut start = true;
    for c in s.chars() {
        if c.is_alphanumeric() {
            if start {
                out.extend(c.to_uppercase());
            } else {
                out.extend(c.to_lowercase());
            }
            start = false;
        } else {
            out.push(c);
            start = true;
        }
    }
    out
}

fn fold(s: &str) -> String {
    s.chars()
        .map(|c| match c.to_lowercase().next().unwrap_or(c) {
            'á' | 'à' | 'â' | 'ã' | 'ä' => 'a',
            'é' | 'è' | 'ê' | 'ë' => 'e',
            'í' | 'ì' | 'î' | 'ï' => 'i',
            'ó' | 'ò' | 'ô' | 'õ' | 'ö' => 'o',
            'ú' | 'ù' | 'û' | 'ü' => 'u',
            'ç' => 'c',
            'ñ' => 'n',
            c => c,
        })
        .collect()
}

fn parse_glyphs(tsv: &'static str, groups: &[&str]) -> Vec<GlyphEntry> {
    tsv.lines()
        .filter_map(|l| {
            let mut it = l.split('\t');
            let text = it.next()?;
            let group: u8 = it.next()?.parse().ok()?;
            let name = it.next()?;
            let kw = it.next().unwrap_or("");
            let gname = groups.get(group as usize).copied().unwrap_or("");
            Some(GlyphEntry { text, group, name, keys: fold(&format!("{name} | {kw} | {gname}")) })
        })
        .collect()
}

fn glyphs(kind: GlyphKind) -> &'static [GlyphEntry] {
    match kind {
        GlyphKind::Emoji => EMOJI.get_or_init(|| parse_glyphs(EMOJI_TSV, &EMOJI_GROUPS)),
        GlyphKind::Symbol => SYMBOLS.get_or_init(|| parse_glyphs(SYMBOLS_TSV, &SYMBOL_GROUPS)),
    }
}

/// Seletor de emoji (Ctrl+.) ou símbolos (Ctrl+,): grade com busca.
struct Glyphs {
    kind: GlyphKind,
    query: String,
    sel: usize,
    top: usize,
    filtered: Vec<usize>,
    panel: Rect,
    cells: Vec<(Rect, usize)>,
}

impl Glyphs {
    fn new(kind: GlyphKind) -> Glyphs {
        let mut g = Glyphs { kind, query: String::new(), sel: 0, top: 0, filtered: Vec::new(), panel: Rect::default(), cells: Vec::new() };
        g.refilter();
        g
    }

    fn refilter(&mut self) {
        let q = fold(self.query.trim());
        let all = glyphs(self.kind);
        let words: Vec<&str> = q.split_whitespace().collect();
        self.filtered = all
            .iter()
            .enumerate()
            .filter(|(_, e)| words.iter().all(|w| e.keys.contains(w)))
            .map(|(i, _)| i)
            .collect();
        self.sel = 0;
        self.top = 0;
    }

    fn move_sel(&mut self, delta: i32) {
        let n = self.filtered.len();
        if n == 0 {
            return;
        }
        let next = self.sel as i32 + delta;
        self.sel = next.clamp(0, n as i32 - 1) as usize;
        let row = self.sel / GLYPH_COLS;
        if row < self.top {
            self.top = row;
        } else if row >= self.top + GLYPH_ROWS {
            self.top = row + 1 - GLYPH_ROWS;
        }
    }

    fn scroll(&mut self, rows: i32) {
        let total_rows = self.filtered.len().div_ceil(GLYPH_COLS);
        let max_top = total_rows.saturating_sub(GLYPH_ROWS);
        self.top = (self.top as i32 + rows).clamp(0, max_top as i32) as usize;
    }
}

#[derive(PartialEq, Eq)]
struct LabelKey {
    text: String,
    size: u32,
    weight: u16,
    max_w: Option<u32>,
    scale: i32,
}

struct FastRenderer<'a, 'c> {
    canvas: &'a mut Canvas<'c>,
    fs: &'a mut FontSystem,
    cache: &'a mut SwashCache,
    ox: i32,
    oy: i32,
}

impl Renderer for FastRenderer<'_, '_> {
    fn rectangle(&mut self, x: i32, y: i32, w: u32, h: u32, color: Color) {
        self.canvas.rect(self.ox + x, self.oy + y, w as i32, h as i32, color);
    }

    fn glyph(&mut self, g: PhysicalGlyph, color: Color) {
        // Texto oculto (marcadores): emoji colorido ignoraria a cor transparente.
        if color.a() == 0 {
            return;
        }
        let Some(img) = self.cache.get_image(self.fs, g.cache_key) else { return };
        let x = self.ox + g.x + img.placement.left;
        let y = self.oy + g.y - img.placement.top;
        let (w, h) = (img.placement.width, img.placement.height);
        match img.content {
            cosmic_text::SwashContent::Mask => self.canvas.blit_mask(x, y, w, h, &img.data, color),
            cosmic_text::SwashContent::Color => self.canvas.blit_rgba(x, y, w, h, &img.data),
            cosmic_text::SwashContent::SubpixelMask => {}
        }
    }
}

/// Desenha um `Buffer` já moldado (`shape_until_scroll`) com o renderizador rápido.
fn render_buffer(b: &Buffer, r: &mut FastRenderer<'_, '_>, color: Color) {
    render_buffer_shifted(b, r, color, |_| 0);
}

/// Idem, com deslocamento vertical por linha (quebras curtas).
fn render_buffer_shifted(b: &Buffer, r: &mut FastRenderer<'_, '_>, color: Color, shift: impl Fn(usize) -> i32) {
    for run in b.layout_runs() {
        let dy = shift(run.line_i);
        r.oy += dy;
        for glyph in run.glyphs {
            let pg = glyph.physical((0.0, run.line_y), 1.0);
            r.glyph(pg, glyph.color_opt.unwrap_or(color));
        }
        render_decoration(r, &run, color);
        r.oy -= dy;
    }
}

/// Desenha o editor (seleção, decorações e glifos) com deslocamento por linha.
/// Réplica de `Editor::render` do cosmic-text, sem cursor (desenhado à parte).
fn render_editor(ed: &Editor<'static>, shift: &[i32], r: &mut FastRenderer<'_, '_>, text_color: Color, selection_color: Color) {
    let sel = ed.selection_bounds();
    ed.with_buffer(|buffer| {
        let buf_w = buffer.size().0.unwrap_or(0.0) as i32;
        for run in buffer.layout_runs() {
            let dy = shift.get(run.line_i).copied().unwrap_or(0);
            r.oy += dy;
            let line_i = run.line_i;
            let line_top = run.line_top as i32;
            let line_h = run.line_height as u32;
            if let Some((start, end)) = sel {
                if line_i >= start.line && line_i <= end.line {
                    let hl: Vec<(f32, f32)> = run.highlight(start, end).collect();
                    if hl.is_empty() && run.glyphs.is_empty() && end.line > line_i {
                        r.rectangle(0, line_top, buf_w.max(0) as u32, line_h, selection_color);
                    } else {
                        let len = hl.len();
                        for (idx, (x, w)) in hl.into_iter().enumerate() {
                            let mut min = x as i32;
                            let mut max = (x + w) as i32;
                            if idx + 1 == len && end.line > line_i {
                                if run.rtl {
                                    min = 0;
                                } else {
                                    max = buf_w;
                                }
                            }
                            r.rectangle(min, line_top, (max - min).max(0) as u32, line_h, selection_color);
                        }
                    }
                }
            }
            render_decoration(r, &run, text_color);
            for glyph in run.glyphs {
                let pg = glyph.physical((0.0, run.line_y), 1.0);
                r.glyph(pg, glyph.color_opt.unwrap_or(text_color));
            }
            r.oy -= dy;
        }
    });
}

/// Buffers já moldados, por chave; a mesma chave pode repetir (células
/// iguais em tabelas diferentes), então cada uma guarda uma pilha.
struct Reuse<T>(HashMap<u64, Vec<T>>);

impl<T> Reuse<T> {
    fn new(items: impl IntoIterator<Item = (u64, T)>) -> Reuse<T> {
        let mut m: HashMap<u64, Vec<T>> = HashMap::new();
        for (k, v) in items {
            m.entry(k).or_default().push(v);
        }
        Reuse(m)
    }
    fn take(&mut self, key: u64) -> Option<T> {
        self.0.get_mut(&key)?.pop()
    }
    fn give(&mut self, key: u64, v: T) {
        self.0.entry(key).or_default().push(v);
    }
}

/// Tempo parado depois do qual a memória é aparada (`App::idle_trim`).
const IDLE_TRIM: Duration = Duration::from_secs(3);

/// `madvise` na maior faixa alinhada a páginas dentro de `ptr..ptr+len`.
///
/// # Safety
/// A faixa precisa estar mapeada e não ser usada enquanto as páginas somem.
unsafe fn release_pages(ptr: *mut u8, len: usize, advice: libc::c_int) {
    let page = 4096usize;
    let start = (ptr as usize).div_ceil(page) * page;
    let end = (ptr as usize + len) / page * page;
    if end > start {
        // SAFETY: repassada ao chamador (faixa dentro de um mapeamento válido).
        unsafe { libc::madvise(start as *mut libc::c_void, end - start, advice) };
    }
}

/// Fontes são mapeadas do disco: as páginas já lidas (a de emoji colorido
/// passa de 7 MB depois do seletor) contam como memória do app. Mapeadas só
/// para leitura, podem ser soltas e voltam do cache de disco no uso.
fn release_font_pages() {
    let Ok(maps) = std::fs::read_to_string("/proc/self/maps") else { return };
    for l in maps.lines() {
        let mut it = l.split_whitespace();
        let (Some(range), Some(perms)) = (it.next(), it.next()) else { continue };
        let path = it.nth(3).unwrap_or("");
        let font = [".ttf", ".otf", ".ttc", ".TTF", ".OTF"].iter().any(|e| path.ends_with(e));
        if !font || !perms.starts_with("r-") {
            continue;
        }
        let Some((a, b)) = range.split_once('-') else { continue };
        let (Ok(a), Ok(b)) = (usize::from_str_radix(a, 16), usize::from_str_radix(b, 16)) else { continue };
        // SAFETY: mapeamento de arquivo só de leitura: as páginas soltas são
        // relidas do arquivo, iguais, no próximo acesso.
        unsafe { release_pages(a as *mut u8, b - a, libc::MADV_DONTNEED) };
    }
}

/// Chave de cache: hash de tudo o que define um texto já moldado. Tabelas,
/// colunas e faixas de imagem reaproveitam o buffer quando a chave se repete,
/// em vez de moldar de novo a cada tecla ou movimento do mouse.
fn cache_key(parts: impl std::hash::Hash) -> u64 {
    use std::hash::Hasher;
    let mut h = std::collections::hash_map::DefaultHasher::new();
    parts.hash(&mut h);
    h.finish()
}

fn prof_add(prof: &mut Option<Prof>, phase: usize, since: Instant) {
    if let Some(p) = prof {
        p.add(phase, since);
    }
}

fn trace(label: &str) {
    if std::env::var_os("FASTNOTES_TRACE").is_some() {
        let ms = START.get().map(|t| t.elapsed().as_micros() as f64 / 1000.0).unwrap_or(0.0);
        eprintln!("[{ms:>7.1} ms] {label}");
    }
}

// =====================================================================
// Instância única: socket Unix em $XDG_RUNTIME_DIR.
// =====================================================================

fn socket_path() -> PathBuf {
    let dir = std::env::var_os("XDG_RUNTIME_DIR").map(PathBuf::from).unwrap_or_else(|| PathBuf::from("/tmp"));
    dir.join(format!("fastnotes-{}.sock", unsafe { libc::getuid() }))
}

/// Se já existe uma instância, pede para ela se ativar e devolve `true`.
fn activate_existing() -> bool {
    let Ok(mut s) = UnixStream::connect(socket_path()) else { return false };
    // Lançadores (KRunner, atalhos) passam um token no ambiente; num terminal
    // não há token, então pedimos um ao compositor (custa ~10 ms).
    let token = std::env::var("XDG_ACTIVATION_TOKEN")
        .ok()
        .filter(|t| !t.is_empty())
        .or_else(fetch_activation_token)
        .unwrap_or_default();
    let _ = s.set_write_timeout(Some(Duration::from_millis(300)));
    writeln!(s, "activate {token}").is_ok()
}

/// Cliente Wayland mínimo só para obter um token xdg-activation.
struct TokenFetcher {
    registry_state: RegistryState,
    token: Option<String>,
}

impl ActivationHandler for TokenFetcher {
    type RequestUdata = ();
    fn new_token(&mut self, token: String, _: &RequestData<()>) {
        self.token = Some(token);
    }
}

delegate_registry!(TokenFetcher);
impl ProvidesRegistryState for TokenFetcher {
    fn registry(&mut self) -> &mut RegistryState {
        &mut self.registry_state
    }
    registry_handlers![];
}
smithay_client_toolkit::delegate_dispatch2!(TokenFetcher);

fn fetch_activation_token() -> Option<String> {
    let conn = Connection::connect_to_env().ok()?;
    let (globals, mut queue) = registry_queue_init::<TokenFetcher>(&conn).ok()?;
    let qh = queue.handle();
    let activation = ActivationState::bind(&globals, &qh).ok()?;
    let mut st = TokenFetcher { registry_state: RegistryState::new(&globals), token: None };
    activation.request_token(
        &qh,
        RequestData { seat_and_serial: None, surface: None, app_id: Some(APP_ID.to_string()), udata: () },
    );
    for _ in 0..20 {
        queue.blocking_dispatch(&mut st).ok()?;
        if st.token.is_some() {
            break;
        }
    }
    st.token
}

fn bind_socket() -> Option<UnixListener> {
    let p = socket_path();
    let _ = std::fs::remove_file(&p);
    let l = UnixListener::bind(&p).ok()?;
    l.set_nonblocking(true).ok()?;
    Some(l)
}

// =====================================================================
// Fontes: um conjunto curado carrega em ~2 ms; o banco completo do sistema
// carrega em segundo plano e substitui o curado (para qualquer script).
// =====================================================================

fn locale() -> String {
    std::env::var("LANG")
        .ok()
        .and_then(|l| l.split('.').next().map(|s| s.replace('_', "-")))
        .filter(|s| !s.is_empty() && s != "C" && s != "POSIX")
        .unwrap_or_else(|| "en-US".to_string())
}

/// Sem compositor Wayland (ex.: sessão "Plasma (X11)", padrão no Kubuntu
/// 24.04): explica no terminal e numa janela do sistema, em vez de travar.
fn no_wayland() {
    let x11 = std::env::var("XDG_SESSION_TYPE").is_ok_and(|t| t == "x11") || std::env::var_os("DISPLAY").is_some();
    let msg = if x11 {
        "O Fast Notes precisa de uma sessão Wayland e esta sessão é X11.\n\n\
         Saia da sessão e, na tela de login, escolha \"Plasma (Wayland)\" \
         (no canto inferior esquerdo, antes de digitar a senha)."
    } else {
        "O Fast Notes não encontrou um compositor Wayland (WAYLAND_DISPLAY).\n\n\
         Abra-o de dentro de uma sessão gráfica Wayland, como \"Plasma (Wayland)\"."
    };
    eprintln!("fastnotes: {}", msg.replace("\n\n", " "));
    // Lançado pelo menu não há terminal: mostra uma janela se der.
    let shown = std::process::Command::new("kdialog").args(["--title", "Fast Notes", "--error", msg]).status().is_ok_and(|s| s.success());
    if !shown {
        let _ = std::process::Command::new("notify-send").args(["-a", "Fast Notes", "Fast Notes precisa de Wayland", msg]).status();
    }
}

fn file_mtime(p: &Path) -> Option<std::time::SystemTime> {
    std::fs::metadata(p).ok()?.modified().ok()
}

/// Observa a pasta de notas (inotify): nomes de arquivo `.md` gravados,
/// renomeados ou apagados ali chegam em `App::on_disk_change`. Sem custo em
/// repouso: o kernel acorda o laço de eventos só quando algo muda.
fn watch_notes(dir: &Path) -> Option<std::fs::File> {
    use std::os::fd::FromRawFd;
    use std::os::unix::ffi::OsStrExt;
    let cdir = std::ffi::CString::new(dir.as_os_str().as_bytes()).ok()?;
    // SAFETY: chamadas simples de libc; o fd passa a pertencer ao File.
    unsafe {
        let fd = libc::inotify_init1(libc::IN_NONBLOCK | libc::IN_CLOEXEC);
        if fd < 0 {
            return None;
        }
        let mask = libc::IN_CLOSE_WRITE | libc::IN_MOVED_TO | libc::IN_MOVED_FROM | libc::IN_DELETE;
        if libc::inotify_add_watch(fd, cdir.as_ptr(), mask) < 0 {
            libc::close(fd);
            return None;
        }
        Some(std::fs::File::from_raw_fd(fd))
    }
}

/// Lê os eventos pendentes do inotify e devolve os nomes `.md` afetados.
fn read_inotify(f: &mut std::fs::File) -> Vec<String> {
    let mut names = Vec::new();
    let mut buf = [0u8; 8192];
    loop {
        let n = match f.read(&mut buf) {
            Ok(n) if n > 0 => n,
            _ => break,
        };
        let mut i = 0;
        // struct inotify_event { int wd; uint32 mask, cookie, len; char name[len]; }
        while i + 16 <= n {
            let len = u32::from_ne_bytes(buf[i + 12..i + 16].try_into().unwrap()) as usize;
            let raw = &buf[i + 16..(i + 16 + len).min(n)];
            let name = String::from_utf8_lossy(raw.split(|&b| b == 0).next().unwrap_or(&[])).into_owned();
            if name.ends_with(".md") && !names.contains(&name) {
                names.push(name);
            }
            i += 16 + len;
        }
    }
    names
}

/// Diretório com `InterVariable.ttf`: instalado pelo install.sh, pacote do
/// sistema ou a pasta `fonts/` do repositório (execução via cargo).
fn inter_dir() -> Option<PathBuf> {
    let mut cands: Vec<PathBuf> = Vec::new();
    let data = std::env::var_os("XDG_DATA_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".local/share")));
    if let Some(d) = data {
        cands.push(d.join("fonts/fastnotes"));
    }
    cands.push(PathBuf::from("/app/share/fonts/fastnotes")); // Flatpak
    cands.push(PathBuf::from("/usr/share/fonts/inter"));
    cands.push(PathBuf::from("/usr/share/fonts/TTF"));
    if let Ok(exe) = std::env::current_exe() {
        if let Some(repo) = exe.ancestors().nth(3) {
            cands.push(repo.join("fonts"));
        }
    }
    cands.into_iter().find(|d| d.join("InterVariable.ttf").is_file())
}

fn load_inter(db: &mut fontdb::Database) -> bool {
    let Some(dir) = inter_dir() else { return false };
    let ok = db.load_font_file(dir.join("InterVariable.ttf")).is_ok();
    let _ = db.load_font_file(dir.join("InterVariable-Italic.ttf"));
    ok
}

/// Pastas onde as distribuições põem a Noto: Arch/Fedora (`noto`), Debian/
/// Ubuntu/Kubuntu (`truetype/noto`, `opentype/noto`); no Flatpak as fontes
/// do sistema aparecem em /run/host/fonts.
const NOTO_DIRS: [&str; 6] = [
    "/usr/share/fonts/noto",
    "/usr/share/fonts/truetype/noto",
    "/usr/share/fonts/opentype/noto",
    "/run/host/fonts/noto",
    "/run/host/fonts/truetype/noto",
    "/run/host/fonts/opentype/noto",
];

fn curated_db() -> Option<fontdb::Database> {
    let files = [
        "NotoSans-Regular.ttf",
        "NotoSans-Bold.ttf",
        "NotoSans-Italic.ttf",
        "NotoSans-BoldItalic.ttf",
        "NotoSansMono-Regular.ttf",
        "NotoSansMono-Bold.ttf",
        "NotoColorEmoji.ttf",
        "NotoSansSymbols-Regular.ttf",
        "NotoSansSymbols2-Regular.ttf",
        "NotoSansMath-Regular.ttf",
    ];
    let mut db = fontdb::Database::new();
    load_inter(&mut db);
    let mut loaded = 0;
    for f in files {
        let Some(path) = NOTO_DIRS.iter().map(|d| Path::new(d).join(f)).find(|p| p.is_file()) else { continue };
        if db.load_font_file(path).is_ok() {
            loaded += 1;
        }
    }
    (loaded >= 2).then_some(db)
}

/// Controles e caracteres de formato (ZWJ, seletores de variação…) não têm glifo.
fn is_format_char(c: char) -> bool {
    c.is_control()
        || matches!(
            c as u32,
            0x200B..=0x200F | 0x2028..=0x202E | 0x2060..=0x206F | 0xFE00..=0xFE0F | 0xFEFF | 0xE0020..=0xE007F
        )
}

fn full_db() -> fontdb::Database {
    let mut db = fontdb::Database::new();
    db.load_system_fonts();
    load_inter(&mut db);
    db
}

fn make_font_system(mut db: fontdb::Database) -> FontSystem {
    let inter = db
        .faces()
        .find_map(|f| f.families.iter().find(|(n, _)| n.starts_with("Inter")).map(|(n, _)| n.clone()));
    INTER.store(inter.is_some(), std::sync::atomic::Ordering::Relaxed);
    match inter {
        Some(name) => db.set_sans_serif_family(name),
        None => db.set_sans_serif_family("Noto Sans"),
    }
    // Mono: a Noto, senão a que a distribuição tiver (Hack é a do KDE).
    let mono = ["Noto Sans Mono", "Hack", "DejaVu Sans Mono", "Liberation Mono", "Ubuntu Mono"]
        .into_iter()
        .find(|m| db.faces().any(|f| f.families.iter().any(|(n, _)| n == m)))
        .unwrap_or("Noto Sans Mono");
    db.set_monospace_family(mono);
    db.set_serif_family("Noto Serif");
    FontSystem::new_with_locale_and_db(locale(), db)
}

// =====================================================================
// Aba: um editor + estado de uma nota.
// =====================================================================

/// Linha que separa páginas no arquivo (comentário HTML: invisível em
/// outros leitores de Markdown).
const PAGE_BREAK: &str = "<!-- página -->";

/// Uma nota aberta: uma ou mais páginas lado a lado, salvas num só arquivo.
struct Tab {
    pages: Vec<Page>,
    /// Página em edição.
    cur: usize,
    /// Rolagem horizontal entre páginas (px).
    hscroll: f32,
    /// Trazer a página atual para a vista no próximo desenho.
    reveal: bool,
    /// Centralizar a página atual na janela no próximo desenho (atalho de página).
    center: bool,
    path: Option<PathBuf>,
    saved_text: String,
    /// mtime do arquivo na última leitura/gravação feita pelo app: outra
    /// mtime no disco = alguém de fora (o bot do Telegram) mudou a nota.
    disk_mtime: Option<std::time::SystemTime>,
    /// Houve conflito com uma gravação de fora: o próximo "salvo" avisa.
    conflict: bool,
    status: String,
    title: String,
    words: usize,
    chars: usize,
    /// Auto-pomodoro: segundos de timers corridos desde a última pausa.
    timer_work: u32,
    /// Cor de fundo desta nota (RRGGBBAA; alfa < ff = janela transparente).
    bg: u32,
    /// Larguras das páginas como estão gravadas em `larguras`.
    saved_ems: Vec<Option<f32>>,
}

impl std::ops::Deref for Tab {
    type Target = Page;
    fn deref(&self) -> &Page {
        &self.pages[self.cur]
    }
}

impl std::ops::DerefMut for Tab {
    fn deref_mut(&mut self) -> &mut Page {
        &mut self.pages[self.cur]
    }
}

/// Uma página: editor, desfazer e layout próprios.
struct Page {
    /// Largura própria desta página (em); `None` = a largura padrão.
    em: Option<f32>,
    editor: Editor<'static>,
    undo: Undo,
    /// (palavras, caracteres) desta página; `None` depois de uma edição.
    counts: Option<(usize, usize)>,
    /// Hashes de blocos de tabela já alinhados (não reformata a cada tecla).
    tables_fmt: HashSet<u64>,
    /// Chave do estilo aplicado a cada linha do buffer (ver `apply_attrs`).
    attr_keys: Vec<u64>,
    /// Chave do que define o layout das tabelas da última vez (`build_tables`).
    tables_key: u64,
    /// Desenhos (blocos ```desenho) desta página.
    draws: Vec<DrawBlock>,
    /// Desenho em edição: (linha da cerca, altura atual em unidades), que pode
    /// mudar antes de ir para o texto (arrastando a borda de baixo).
    draw_live: Option<(usize, f32)>,
    editor_size: (f32, f32),
    /// Largura disponível para tabelas: da coluna de texto até a margem direita.
    wide_w: f32,
    metrics_key: (i32, i32),
    lines: Vec<md::LineInfo>,
    last_line: usize,
    /// Prévia de cor da roda: (início, fim, cor).
    preview: Option<(Cursor, Cursor, u32)>,
    /// Blocos de colunas (`:::` … `:::`), com um sub-buffer por coluna.
    columns: Vec<ColBlock>,
    /// Tabelas renderizadas como células proporcionais (um sub-buffer por célula).
    tables: Vec<TableBlock>,
    /// Deslocamento vertical (px) dos glifos de cada linha (quebra curta).
    line_shift: Vec<i32>,
    /// Imagens em linha do buffer principal, já com tamanho na tela.
    inline_imgs: Vec<InlineImg>,
    /// Linhas com imagem, desenhadas como faixas de trechos.
    img_rows: Vec<ImgRow>,
    /// Análise Markdown das linhas da última vez (só linhas novas são analisadas).
    line_hashes: Vec<u64>,
}

/// Imagem em linha pronta para desenhar: posição do glifo reservado e tamanho.
/// Bloco ```desenho: da cerca de abertura (`start`) à de fecho (`end`).
struct DrawBlock {
    start: usize,
    end: usize,
    doc: draw::Doc,
}

/// Escala do desenho: px por unidade (1 unidade = 1 px no zoom padrão).
fn draw_unit(font_px: f32) -> f32 {
    font_px / ZOOM_DEFAULT as f32
}

struct InlineImg {
    line: usize,
    start: usize,
    end: usize,
    path: String,
    w: u32,
}

/// Linha com imagem desenhada como faixa: texto | imagem | texto. A imagem
/// age como uma coluna: cada trecho de texto quebra dentro da própria largura,
/// ao lado dela (sem pular para cima ou para baixo da imagem).
struct ImgRow {
    line: usize,
    h: f32,
    w: f32,
    segs: Vec<ImgSeg>,
    /// (índice em `inline_imgs`, x, y) de cada imagem da linha.
    imgs: Vec<(usize, f32, f32)>,
    key: u64,
}

/// Trecho de texto entre imagens (intervalo de bytes da linha crua).
struct ImgSeg {
    start: usize,
    end: usize,
    x: f32,
    y: f32,
    /// Até onde (x) um clique ainda cai neste trecho.
    hit_end: f32,
    buffer: Buffer,
}

/// Trecho clicável de uma faixa de imagem.
struct SegHit {
    rect: Rect,
    line: usize,
    start: usize,
    ri: usize,
    si: usize,
    tx: i32,
    ty: i32,
}

/// Imagem desenhada na tela (para selecionar, mover e redimensionar).
struct ImgHit {
    rect: Rect,
    line: usize,
    start: usize,
    end: usize,
}

/// Arrasto de borda/canto de imagem em andamento.
struct ImgDrag {
    line: usize,
    start: usize,
    end: usize,
    w0: i32,
    h0: i32,
    x0: i32,
    y0: i32,
    /// Borda pega: `sx` -1 esquerda / 1 direita, `sy` -1 topo / 1 fundo (0 = nenhuma).
    edge: (i8, i8),
}

/// Imagem sendo arrastada para outra posição; só é gravada ao soltar.
struct ImgMove {
    line: usize,
    start: usize,
    end: usize,
    x0: i32,
    y0: i32,
    /// Passou do limiar de arraste (antes disso é só um clique).
    active: bool,
}

/// Prévia (fantasma) da imagem no ponto onde vai cair.
struct ImgGhost {
    path: String,
    w: u32,
    target: Cursor,
}

const IMG_MIN_W: u32 = 24;
/// Faixa (px lógicos) em volta da borda da imagem que redimensiona.
const IMG_EDGE: f32 = 5.0;
const IMG_PAD: f32 = 0.25;
/// Distância (px lógicos) que o mouse anda antes de virar arraste.
const DRAG_SLOP: f32 = 4.0;

/// Tabela desenhada no espaço das suas linhas `|`: colunas com largura pelo
/// conteúdo, números à direita, réguas horizontais suaves.
struct TableBlock {
    start: usize,
    end: usize,
    w: f32,
    col_x: Vec<f32>,
    col_w: Vec<f32>,
    /// 0 esquerda, 1 centro, 2 direita.
    align: Vec<u8>,
    row_h: f32,
    font: f32,
    hpad: f32,
    vpad: f32,
    rows: Vec<TableRow>,
}

struct TableRow {
    line: usize,
    cells: Vec<TableCell>,
}

struct TableCell {
    /// Intervalo (bytes) do conteúdo da célula na linha crua, sem espaços das pontas.
    start: usize,
    end: usize,
    w: f32,
    buffer: Buffer,
    key: u64,
}

/// Célula clicável: retângulo na tela e origem do texto.
struct CellHit {
    rect: Rect,
    line: usize,
    bi: usize,
    ri: usize,
    ci: usize,
    tx: i32,
}

/// Índice da célula que contém a posição `idx` da linha crua.
fn cell_index(pipes: &[usize], idx: usize, ncells: usize) -> usize {
    pipes.iter().filter(|&&p| p < idx).count().saturating_sub(1).min(ncells.saturating_sub(1))
}

/// Largura mínima de uma coluna, em px, ao arrastar o divisor.
const COL_MIN_W: f32 = 48.0;
/// Meia largura da área de arraste do divisor de colunas.
const COL_GRIP: i32 = 5;
/// Tempo para o segundo clique na lixeira da página confirmar.
const PAGE_TRASH_CONFIRM: Duration = Duration::from_secs(4);

/// Larguras em px a partir das porcentagens de `::: 30 70`, relativas à
/// largura de leitura `base` (faltando ou inválidas → iguais, somando 100 %).
/// A soma pode passar de 100 %: o bloco se estende até `max` (margem direita).
fn col_widths(pct: Vec<u16>, n: usize, base: f32, max: f32) -> Vec<f32> {
    let pct: Vec<f32> = if pct.len() == n { pct.into_iter().map(f32::from).collect() } else { vec![100.0 / n as f32; n] };
    let sum: f32 = pct.iter().sum::<f32>().max(1.0);
    let avail = (base * sum / 100.0).min(max.max(base));
    let min = COL_MIN_W.min(avail / n as f32);
    let mut w: Vec<f32> = pct.iter().map(|p| (avail * p / sum).max(min)).collect();
    // Se o mínimo empurrou a soma para cima, tira o excesso das mais largas.
    let excess = w.iter().sum::<f32>() - avail;
    if excess > 0.5 {
        let room: f32 = w.iter().map(|x| x - min).sum::<f32>().max(1.0);
        for x in &mut w {
            *x -= excess * (*x - min) / room;
        }
    }
    w
}

/// Arraste do divisor entre as colunas `ci - 1` e `ci` do bloco `bi`
/// (`ci == n`: borda direita, que alarga o bloco inteiro).
struct ColDrag {
    bi: usize,
    ci: usize,
    /// Linha `:::` de abertura, onde ficam as porcentagens.
    line: usize,
    x0: i32,
    /// Larguras (px) no início do arraste; 100 % e máximo do bloco.
    w0: Vec<f32>,
    base: f32,
    max: f32,
}

/// Bloco de colunas renderizado no espaço da linha `:::` inicial.
struct ColBlock {
    start: usize,
    /// Última linha do bloco (o `:::` de fecho, ou a última linha se não houver).
    end: usize,
    height: f32,
    /// Espaço entre colunas; largura das colunas somadas a 100 % (medida de
    /// leitura) e o máximo até a margem direita (px).
    gap: f32,
    base: f32,
    max: f32,
    cols: Vec<ColText>,
}

struct ColText {
    first: usize,
    last: usize,
    /// Linha do sub-buffer → linha real (linhas dobradas ficam de fora).
    map: Vec<usize>,
    x: f32,
    w: f32,
    buffer: Buffer,
    key: u64,
}

impl ColText {
    fn sub_line(&self, main: usize) -> Option<usize> {
        self.map.iter().position(|&m| m == main)
    }
}

impl Tab {
    fn new(font_system: &mut FontSystem, font_px: f32) -> Tab {
        Tab {
            pages: vec![Page::new(font_system, font_px)],
            cur: 0,
            hscroll: 0.0,
            reveal: false,
            center: false,
            path: None,
            saved_text: String::new(),
            disk_mtime: None,
            conflict: false,
            status: "nova nota".to_string(),
            title: "Nova nota".to_string(),
            words: 0,
            chars: 0,
            timer_work: 0,
            bg: store::DEFAULT_BG,
            saved_ems: Vec::new(),
        }
    }

    /// Larguras próprias das páginas (sem os `None` do fim).
    fn ems(&self) -> Vec<Option<f32>> {
        let mut v: Vec<Option<f32>> = self.pages.iter().map(|p| p.em).collect();
        while v.last() == Some(&None) {
            v.pop();
        }
        v
    }

    /// Aplica as larguras lidas de `larguras`.
    fn set_ems(&mut self, ems: Vec<Option<f32>>) {
        for (i, pg) in self.pages.iter_mut().enumerate() {
            pg.em = ems.get(i).copied().flatten().map(|e| e.clamp(PAGE_MIN_EM, PAGE_MAX_EM));
        }
        self.saved_ems = self.ems();
    }

    /// Grava as larguras das páginas se mudaram (só notas com arquivo).
    fn save_ems(&mut self, store: &Store) {
        let ems = self.ems();
        if ems != self.saved_ems {
            if let Some(p) = &self.path {
                store.set_widths(p, &ems);
                self.saved_ems = ems;
            }
        }
    }

    /// Texto da nota inteira: páginas separadas por `PAGE_BREAK`.
    fn text(&self) -> String {
        let parts: Vec<String> = self.pages.iter().map(Page::page_text).collect();
        parts.join(&format!("\n{PAGE_BREAK}\n"))
    }

    /// Título e contadores. Só as páginas alteradas (`counts == None`) são
    /// contadas de novo: digitar numa nota de várias páginas não relê todas.
    fn update_derived(&mut self) {
        if self.pages.first().is_some_and(|p| p.counts.is_none()) {
            let t = store::title_of(&self.pages[0].page_text());
            self.title = if t.is_empty() { "Nova nota".to_string() } else { t };
        }
        let (mut words, mut chars) = (0, 0);
        for p in &mut self.pages {
            let (w, c) = match p.counts {
                Some(wc) => wc,
                None => {
                    let t = p.page_text();
                    let wc = (t.split_whitespace().count(), t.chars().count());
                    p.counts = Some(wc);
                    wc
                }
            };
            words += w;
            chars += c;
        }
        (self.words, self.chars) = (words, chars);
    }

    /// Depois de editar a página atual.
    fn on_text_changed(&mut self) {
        let cur = self.cur;
        self.pages[cur].counts = None;
        self.update_derived();
        self.status = "editando…".to_string();
    }

    fn is_empty_new(&self) -> bool {
        self.path.is_none() && self.text().trim().is_empty()
    }

    fn load(&mut self, text: &str, fs: &mut FontSystem, images: &mut ImageCache, font_px: f32) {
        let text = &md::format_tables_in_text(text);
        // Linhas agrupadas entre os separadores: o inverso exato de `text()`.
        let mut groups: Vec<Vec<&str>> = vec![Vec::new()];
        for line in text.split('\n') {
            if line.trim() == PAGE_BREAK {
                groups.push(Vec::new());
            } else {
                groups.last_mut().expect("sempre há uma página").push(line);
            }
        }
        let parts: Vec<String> = groups.iter().map(|g| g.join("\n")).collect();
        while self.pages.len() < parts.len() {
            self.pages.push(Page::new(fs, font_px));
        }
        self.pages.truncate(parts.len());
        for (pg, t) in self.pages.iter_mut().zip(&parts) {
            pg.metrics_key = (0, 0);
            pg.set_text(t, fs, images, font_px);
        }
        self.cur = self.cur.min(self.pages.len() - 1);
        self.saved_text = text.to_string();
        self.update_derived();
    }

    /// Salva se mudou. Nota esvaziada vai para a lixeira. Devolve se gravou.
    fn save(&mut self, store: &Store) -> bool {
        let text = self.text();
        if text == self.saved_text {
            self.save_ems(store);
            return false;
        }
        if text.trim().is_empty() {
            if let Some(p) = self.path.take() {
                let _ = store.trash(&p);
            }
            self.saved_text = text;
            self.status = "nova nota".to_string();
            return true;
        }
        let (path, fresh) = match &self.path {
            Some(p) => (p.clone(), false),
            None => {
                let p = store.new_path();
                self.path = Some(p.clone());
                (p, true)
            }
        };
        match store.write(&path, &text) {
            Ok(()) => {
                if fresh && self.bg != store::DEFAULT_BG {
                    // Primeira gravação de uma nota que já ganhou fundo próprio.
                    store.set_bg(&path, self.bg);
                }
                self.disk_mtime = file_mtime(&path);
                self.saved_text = text;
                self.save_ems(store);
                self.status = if std::mem::take(&mut self.conflict) {
                    format!("salvo · {} · a versão de fora está na lixeira", store::now_hm())
                } else {
                    format!("salvo · {}", store::now_hm())
                };
            }
            Err(e) => self.status = format!("erro ao salvar: {e}"),
        }
        true
    }
}

impl Page {
    fn new(font_system: &mut FontSystem, font_px: f32) -> Page {
        let mut b = Buffer::new(font_system, Metrics::new(font_px, body_lh(font_px)));
        b.set_wrap(Wrap::WordOrGlyph);
        b.set_tab_width(4);
        Page {
            em: None,
            editor: Editor::new(b),
            undo: Undo::default(),
            editor_size: (0.0, 0.0),
            wide_w: 0.0,
            metrics_key: (0, 0),
            lines: Vec::new(),
            last_line: 0,
            preview: None,
            columns: Vec::new(),
            tables: Vec::new(),
            line_shift: Vec::new(),
            inline_imgs: Vec::new(),
            img_rows: Vec::new(),
            line_hashes: Vec::new(),
            counts: None,
            tables_fmt: HashSet::new(),
            attr_keys: Vec::new(),
            tables_key: 0,
            draws: Vec::new(),
            draw_live: None,
        }
    }

    /// Troca o texto da página (cursor no fim, histórico limpo).
    fn set_text(&mut self, text: &str, fs: &mut FontSystem, images: &mut ImageCache, font_px: f32) {
        self.counts = None;
        self.attr_keys.clear();
        let attrs = Attrs::new().family(Family::SansSerif).color(WHITE);
        self.editor.with_buffer_mut(|b| b.set_text(text, &attrs, Shaping::Advanced, None));
        let end = self.end_cursor();
        self.editor.set_selection(Selection::None);
        self.editor.set_cursor(end);
        self.editor.set_redraw(true);
        self.undo.clear();
        self.last_line = end.line;
        self.restyle(fs, images, font_px);
    }

    /// Coluna que contém a linha `line`, se houver: (bloco, coluna).
    fn column_of(&self, line: usize) -> Option<(usize, usize)> {
        for (bi, b) in self.columns.iter().enumerate() {
            for (ci, c) in b.cols.iter().enumerate() {
                if line >= c.first && line <= c.last {
                    return Some((bi, ci));
                }
            }
        }
        None
    }

    /// Bloco de colunas que contém a linha (de conteúdo ou estrutural).
    fn col_block_of(&self, line: usize) -> Option<usize> {
        self.columns.iter().position(|b| line >= b.start && line <= b.end)
    }

    /// Linha estrutural (`:::` de abertura ou o `|||` que antecede a coluna `ci`).
    fn col_sep_line(&self, bi: usize, ci: usize) -> Option<usize> {
        let b = self.columns.get(bi)?;
        if ci == 0 {
            return Some(b.start);
        }
        (b.start + 1..=b.end).filter(|&k| self.lines[k].block == Block::ColSep).nth(ci - 1)
    }

    /// Bloco de colunas só com linhas vazias (uma por coluna, no máximo).
    fn col_block_empty(&self, bi: usize) -> bool {
        let Some(b) = self.columns.get(bi) else { return false };
        (b.start + 1..b.end).all(|k| matches!(self.lines[k].block, Block::ColSep) || self.line_text(k).trim().is_empty())
            && b.cols.iter().all(|c| c.map.len() <= 1)
    }


    fn page_text(&self) -> String {
        self.editor.with_buffer(|b| {
            let mut s = String::new();
            for (i, l) in b.lines.iter().enumerate() {
                if i > 0 {
                    s.push('\n');
                }
                s.push_str(l.text());
            }
            s
        })
    }

    fn line_texts(&self) -> Vec<String> {
        self.editor.with_buffer(|b| b.lines.iter().map(|l| l.text().to_string()).collect())
    }

    fn line_text(&self, i: usize) -> String {
        self.editor.with_buffer(|b| b.lines.get(i).map(|l| l.text().to_string()).unwrap_or_default())
    }

    /// Altura (px) de cada linha do buffer: a do layout quando a linha já foi
    /// diagramada, senão uma estimativa (linhas escondidas ≈ 1 px).
    fn line_heights(&self) -> Vec<f32> {
        self.editor.with_buffer(|b| {
            let lh = b.metrics().line_height;
            b.lines
                .iter()
                .enumerate()
                .map(|(i, l)| match l.layout_opt() {
                    Some(ls) => ls.iter().map(|x| x.line_height_opt.unwrap_or(lh)).sum(),
                    None if self.lines.get(i).is_some_and(|li| li.folded || (li.draw.is_some() && li.block != Block::Draw)) => 1.0,
                    None => lh,
                })
                .collect()
        })
    }

    /// Rolagem vertical: (topo visível, altura total, altura da vista), em px.
    fn vmetrics(&self) -> (f32, f32, f32) {
        let hs = self.line_heights();
        let (scroll, view) = self.editor.with_buffer(|b| (b.scroll(), b.size().1.unwrap_or(0.0)));
        let top = hs[..scroll.line.min(hs.len())].iter().sum::<f32>() + scroll.vertical;
        (top, hs.iter().sum(), view)
    }

    /// Rola para que o topo visível fique em `y` px.
    fn scroll_to_px(&mut self, y: f32) {
        let hs = self.line_heights();
        let mut acc = 0.0;
        let mut line = 0;
        while line + 1 < hs.len() && acc + hs[line] <= y {
            acc += hs[line];
            line += 1;
        }
        let vertical = (y - acc).max(0.0);
        self.editor.with_buffer_mut(|b| b.set_scroll(cosmic_text::Scroll::new(line, vertical, 0.0)));
    }

    /// A linha pode ser arrastada pela alça ⠿ (não faz parte de tabela,
    /// colunas, código, desenho nem está escondida).
    fn draggable(&self, i: usize) -> bool {
        self.lines.get(i).is_some_and(|l| {
            !l.folded
                && l.col.is_none()
                && l.draw.is_none()
                && !matches!(l.block, Block::Table | Block::TableSep | Block::Fence | Block::Code | Block::ColStart | Block::ColSep | Block::ColEnd | Block::Draw | Block::Image)
        })
    }

    /// Linha de estrutura (tabela, código, colunas, desenho): não dá para
    /// soltar linhas entre duas delas.
    fn structural(&self, i: usize) -> bool {
        self.lines.get(i).is_some_and(|l| {
            l.col.is_some() || l.draw.is_some() || matches!(l.block, Block::Table | Block::TableSep | Block::Fence | Block::Code | Block::ColStart | Block::ColSep | Block::Draw)
        })
    }

    /// Cabeçalho do toggle mais próximo que contém a linha `i` (recuada sob
    /// ele). Linha vazia sem recuo não está em toggle nenhum.
    fn toggle_parent(&self, i: usize) -> Option<usize> {
        self.editor.with_buffer(|b| {
            let ws = |t: &str| t.len() - t.trim_start_matches([' ', '\t']).len();
            let mut ind = ws(b.lines.get(i)?.text());
            for k in (0..i).rev() {
                if ind == 0 {
                    return None;
                }
                let t = b.lines[k].text();
                if t.trim().is_empty() {
                    continue;
                }
                let wk = ws(t);
                if wk < ind {
                    if matches!(self.lines.get(k).map(|l| l.block), Some(Block::Toggle(_))) {
                        return Some(k);
                    }
                    ind = wk;
                }
            }
            None
        })
    }

    /// Última linha do conteúdo do toggle cujo cabeçalho é `h` (ou o próprio `h`).
    fn toggle_end(&self, h: usize) -> usize {
        self.editor.with_buffer(|b| {
            let ws = |t: &str| t.len() - t.trim_start_matches([' ', '\t']).len();
            let base = ws(b.lines[h].text());
            let mut last = h;
            for (j, l) in b.lines.iter().enumerate().skip(h + 1) {
                let t = l.text();
                if t.trim().is_empty() {
                    // Linha só de espaços recuada também é conteúdo.
                    if ws(t) > base {
                        last = j;
                    }
                    continue;
                }
                if ws(t) <= base {
                    break;
                }
                last = j;
            }
            last
        })
    }

    fn end_cursor(&self) -> Cursor {
        self.editor.with_buffer(|b| {
            let last = b.lines.len().saturating_sub(1);
            Cursor::new(last, b.lines.get(last).map(|l| l.text().len()).unwrap_or(0))
        })
    }





    /// Reaplica os estilos Markdown em todas as linhas.
    fn restyle(&mut self, fs: &mut FontSystem, images: &mut ImageCache, font_px: f32) {
        let texts = self.line_texts();
        let prev = std::mem::take(&mut self.lines);
        self.lines = md::analyze_reuse(texts.iter().map(String::as_str), prev, &mut self.line_hashes);
        self.line_shift = compute_shifts(&self.lines, font_px);
        let cursor_line = self.editor.cursor().line;
        self.build_columns(fs, font_px, cursor_line, &texts);
        let cursor = self.editor.cursor();
        self.build_tables(fs, font_px, cursor, &texts);
        self.build_img_rows(fs, images, font_px, cursor_line, &texts);
        self.build_draws(&texts);
        self.apply_attrs(images, font_px, 0..texts.len(), &texts);
    }

    /// Só os estilos das linhas `range` (a prévia de cor muda apenas a
    /// seleção; colunas, tabelas e imagens continuam valendo).
    fn restyle_lines(&mut self, images: &mut ImageCache, font_px: f32, range: std::ops::Range<usize>) {
        let n = self.lines.len();
        let range = range.start.min(n)..range.end.min(n);
        let mut texts = vec![String::new(); range.start];
        texts.extend(range.clone().map(|i| self.line_text(i)));
        self.apply_attrs(images, font_px, range, &texts);
    }

    /// Calcula e aplica os atributos das linhas `range` no buffer principal
    /// (`texts[i]`: texto da linha `i`). Linhas cujo estilo não mudou desde a
    /// última vez (mesma chave) ficam como estão: a cada tecla só a linha
    /// editada e as vizinhas afetadas são refeitas.
    fn apply_attrs(&mut self, images: &mut ImageCache, font_px: f32, range: std::ops::Range<usize>, texts: &[String]) {
        let cursor_line = self.editor.cursor().line;
        let row_h: Vec<(usize, f32)> = self.img_rows.iter().map(|r| (r.line, r.h)).collect();
        let lines = &self.lines;
        if self.attr_keys.len() != lines.len() {
            // Linhas entraram ou saíram: as chaves por posição não valem mais.
            self.attr_keys = vec![0; lines.len()];
        }
        let mut out: Vec<(usize, AttrsList)> = Vec::with_capacity(range.len());
        {
            for i in range {
                let Some(info) = lines.get(i) else { break };
                let preview_part = match self.preview {
                    Some((a, b, c)) if i >= a.line && i <= b.line => Some((if i == a.line { a.index } else { 0 }, if i == b.line { b.index } else { usize::MAX }, c)),
                    _ => None,
                };
                let img_missing = info.images.iter().any(|im| images.get(&im.path).is_none());
                let tbl_h = (info.block == Block::Table).then(|| self.tables.iter().find(|t| i >= t.start && i <= t.end).map(|t| t.row_h.to_bits()));
                let img_h = row_h.iter().find(|(l, _)| *l == i).map(|(_, h)| h.to_bits());
                let draw_h = info.draw.map(|s| if s == i { self.draw_height(i, font_px).to_bits() } else { 0 });
                let col_h = (info.block == Block::ColStart).then(|| {
                    let inner = lines[i + 1..].iter().take_while(|l| l.col.is_some() || matches!(l.block, Block::ColSep)).count();
                    (self.columns.iter().find(|b| b.start == i).map(|b| b.height.to_bits()), inner)
                });
                // O hash da linha (texto + bloco de código) já determina os trechos.
                let key = cache_key((
                    self.line_hashes.get(i).copied().unwrap_or_else(|| cache_key(texts[i].as_str())),
                    info.block,
                    (info.folded, info.col),
                    self.line_shift.get(i).copied().unwrap_or(0),
                    (tbl_h, img_h, col_h, draw_h),
                    preview_part,
                    (i == cursor_line, img_missing, font_px.to_bits()),
                ));
                if self.attr_keys[i] == key {
                    continue;
                }
                self.attr_keys[i] = key;
                let mut base = Attrs::new().family(Family::SansSerif).color(WHITE).letter_spacing(tracking(font_px));
                let mut line_h = body_lh(font_px);
                match info.block {
                    Block::Heading(l) => {
                        let k = HEADING_SCALE[(l as usize - 1).min(5)];
                        let fs = (font_px * k).round();
                        line_h = heading_lh(fs);
                        base = base.metrics(Metrics::new(fs, line_h)).weight(Weight::BOLD).letter_spacing(tracking(fs));
                    }
                    Block::Space => {
                        // Meio espaço: metade de uma linha em branco; o `<br>`
                        // aparece pequeno e apagado só na linha do cursor.
                        line_h = (font_px * SPACE_LEADING).round();
                        base = base.metrics(Metrics::new((font_px * 0.6).round().max(1.0), line_h));
                    }
                    _ => {}
                }
                let shift = self.line_shift.get(i).copied().unwrap_or(0);
                if shift > 0 {
                    let fsize = match info.block {
                        Block::Heading(l) => (font_px * HEADING_SCALE[(l as usize - 1).min(5)]).round(),
                        _ => font_px,
                    };
                    line_h -= 2.0 * shift as f32;
                    base = base.metrics(Metrics::new(fsize, line_h));
                }
                if info.block == Block::Draw {
                    // A cerca ocupa a altura do desenho; o resto do bloco some.
                    let h = self.draw_height(i, font_px).max(1.0);
                    let tiny = Attrs::new().metrics(Metrics::new(1.0, h)).color(TRANSPARENT);
                    out.push((i, AttrsList::new(&tiny)));
                    continue;
                }
                if info.folded || info.col.is_some() || info.draw.is_some() || matches!(info.block, Block::ColSep | Block::ColEnd | Block::TableSep) {
                    let tiny = Attrs::new().metrics(Metrics::new(1.0, 1.0)).color(TRANSPARENT);
                    out.push((i, AttrsList::new(&tiny)));
                    continue;
                }
                if info.block == Block::Table {
                    // A linha crua fica invisível; as células são desenhadas por cima.
                    let h = self.tables.iter().find(|t| i >= t.start && i <= t.end).map(|t| t.row_h).unwrap_or(line_h);
                    let tiny = Attrs::new().metrics(Metrics::new(1.0, h)).color(TRANSPARENT);
                    out.push((i, AttrsList::new(&tiny)));
                    continue;
                }
                if let Some(&(_, h)) = row_h.iter().find(|(l, _)| *l == i) {
                    // Linha com imagem: a crua fica invisível com a altura da faixa.
                    let tiny = Attrs::new().metrics(Metrics::new(1.0, h)).color(TRANSPARENT);
                    out.push((i, AttrsList::new(&tiny)));
                    continue;
                }
                if info.block == Block::ColStart {
                    // A linha `:::` ocupa a altura do bloco de colunas (menos as linhas de 1 px).
                    let h = self.columns.iter().find(|b| b.start == i).map(|b| b.height).unwrap_or(1.0);
                    let inner = lines[i + 1..].iter().take_while(|l| l.col.is_some() || matches!(l.block, Block::ColSep)).count() as f32 + 1.0;
                    let tiny = Attrs::new().metrics(Metrics::new(1.0, (h - inner).max(1.0))).color(TRANSPARENT);
                    out.push((i, AttrsList::new(&tiny)));
                    continue;
                }
                let mut list = AttrsList::new(&base);
                let preview_spans;
                let spans: &[(std::ops::Range<usize>, md::Flags)] = match self.preview {
                    Some((a, b, c)) if i >= a.line && i <= b.line => {
                        let len = texts[i].len();
                        let start = if i == a.line { a.index } else { 0 };
                        let end = if i == b.line { b.index } else { len };
                        preview_spans = md::recolor(&info.spans, len, start..end, c);
                        &preview_spans
                    }
                    _ => &info.spans,
                };
                for (r, f) in spans {
                    list.add_span(r.clone(), &attrs_for(base.clone(), *f, i == cursor_line || img_missing, line_h));
                }
                out.push((i, list));
            }
        }
        self.editor.with_buffer_mut(|b| {
            for (i, list) in out {
                if let Some(bl) = b.lines.get_mut(i) {
                    bl.set_attrs_list(list);
                }
            }
        });
    }

    /// Linhas reescritas por uma alteração (apagar + inserir) voltam com o
    /// estilo padrão do editor, mesmo com o texto igual: a chave de estilo
    /// delas é esquecida para `apply_attrs` refazer.
    fn touch_lines(&mut self, ch: &Change) {
        for it in &ch.items {
            let a = it.start.line.min(it.end.line);
            let b = it.start.line.max(it.end.line) + it.text.matches('\n').count();
            for k in self.attr_keys.iter_mut().skip(a).take(b + 1 - a) {
                *k = 0;
            }
        }
    }

    /// Lê os blocos ```desenho da página.
    fn build_draws(&mut self, texts: &[String]) {
        self.draws.clear();
        for (i, info) in self.lines.iter().enumerate() {
            if info.block != Block::Draw {
                continue;
            }
            let end = (i..self.lines.len()).take_while(|&j| self.lines[j].draw == Some(i)).last().unwrap_or(i);
            let body_end = if end > i && self.lines[end].block == Block::Fence { end } else { end + 1 };
            let body: Vec<&str> = texts[i + 1..body_end.max(i + 1)].iter().map(String::as_str).collect();
            self.draws.push(DrawBlock { start: i, end, doc: draw::Doc::parse(&texts[i], &body) });
        }
    }

    /// Altura (px) do desenho que começa na linha `start`.
    fn draw_height(&self, start: usize, font_px: f32) -> f32 {
        let units = match self.draw_live {
            Some((l, h)) if l == start => h,
            _ => self.draws.iter().find(|d| d.start == start).map_or(draw::DEFAULT_H, |d| d.doc.height),
        };
        (units * draw_unit(font_px)).round()
    }

    /// Trecho `a..b` da linha `info` como buffer próprio (estilos do Markdown).
    #[allow(clippy::too_many_arguments)]
    fn seg_buffer(fs: &mut FontSystem, text: &str, info: &md::LineInfo, a: usize, b: usize, editing: bool, font_px: f32, width: Option<f32>) -> Buffer {
        let (base, line_h) = Self::line_base(info, font_px);
        let mut pieces: Vec<(&str, Attrs<'static>)> = Vec::new();
        let mut pos = a;
        for (r, f) in &info.spans {
            let (rs, re) = (r.start.max(a), r.end.min(b));
            if rs >= re {
                continue;
            }
            if rs > pos {
                pieces.push((&text[pos..rs], base.clone()));
            }
            pieces.push((&text[rs..re], attrs_for(base.clone(), *f, editing, line_h)));
            pos = re;
        }
        if pos < b {
            pieces.push((&text[pos..b], base.clone()));
        }
        let mut buffer = Buffer::new(fs, Metrics::new(font_px, body_lh(font_px)));
        buffer.set_wrap(Wrap::WordOrGlyph);
        buffer.set_tab_width(4);
        buffer.set_size(width, None);
        buffer.set_rich_text(pieces.iter().map(|(t, a)| (*t, a.clone())), &base, Shaping::Advanced, None);
        buffer.shape_until_scroll(fs, false);
        buffer
    }

    /// Linhas com imagens: mede cada imagem e monta a faixa texto | imagem | texto.
    /// Os trechos ficam com a largura natural quando cabem; senão dividem o
    /// espaço livre (os curtos primeiro) e quebram dentro dele.
    fn build_img_rows(&mut self, fs: &mut FontSystem, images: &mut ImageCache, font_px: f32, cursor_line: usize, texts: &[String]) {
        self.inline_imgs.clear();
        let mut old = Reuse::new(std::mem::take(&mut self.img_rows).into_iter().map(|r| (r.key, r)));
        let text_w = if self.editor_size.0 > 0.0 { self.editor_size.0 } else { 600.0 };
        let wide_w = self.wide_w.max(text_w);
        let max_w = wide_w as u32;
        let gap = (font_px * 0.375).round();
        let pad = (font_px * IMG_PAD).round();
        let min_seg = (font_px * 4.0).round();
        let lh = body_lh(font_px);
        for (i, info) in self.lines.iter().enumerate() {
            if info.images.is_empty()
                || info.folded
                || info.col.is_some()
                || info.draw.is_some()
                || matches!(info.block, Block::Table | Block::TableSep | Block::ColStart | Block::ColSep | Block::ColEnd | Block::Fence | Block::Code)
            {
                continue;
            }
            // Alguma imagem faltando: a linha fica como texto cru (para corrigir o caminho).
            let sizes: Option<Vec<(u32, u32)>> = info
                .images
                .iter()
                .map(|im| {
                    images.get(&im.path).map(|(bw, bh)| {
                        let w = im.width.unwrap_or(bw.min(max_w)).clamp(IMG_MIN_W, max_w.max(IMG_MIN_W));
                        (w, (bh as u64 * w as u64 / bw.max(1) as u64).max(1) as u32)
                    })
                })
                .collect();
            let Some(sizes) = sizes else { continue };
            let text = &texts[i];
            let key = cache_key((text, &info.spans, info.block, &sizes, i == cursor_line, font_px.to_bits(), text_w.to_bits(), wide_w.to_bits()));
            if let Some(mut row) = old.take(key) {
                row.line = i;
                for (j, im) in info.images.iter().enumerate() {
                    row.imgs[j].0 = self.inline_imgs.len();
                    self.inline_imgs.push(InlineImg { line: i, start: im.start, end: im.end, path: im.path.clone(), w: sizes[j].0 });
                }
                self.img_rows.push(row);
                continue;
            }
            let mut ranges = Vec::new();
            let mut prev = 0;
            for im in &info.images {
                ranges.push((prev, im.start));
                prev = im.end;
            }
            ranges.push((prev, text.len()));
            let n = ranges.len();
            let editing = i == cursor_line;
            let mut bufs: Vec<Buffer> = ranges.iter().map(|&(a, b)| Self::seg_buffer(fs, text, info, a, b, editing, font_px, None)).collect();
            let full: Vec<bool> = ranges.iter().map(|&(a, b)| b > a).collect();
            let nat: Vec<f32> = bufs.iter().map(|b| b.layout_runs().map(|r| r.line_w).fold(0.0, f32::max).ceil() + 2.0).collect();
            let img_total: f32 = sizes.iter().map(|s| s.0 as f32).sum();
            // Margem entre texto e imagem, a não ser que o texto já tenha um espaço ali.
            let gap_l: Vec<f32> = ranges.iter().enumerate().map(|(k, &(a, b))| if k > 0 && b > a && !text[a..b].starts_with(char::is_whitespace) { gap } else { 0.0 }).collect();
            let gap_r: Vec<f32> = ranges.iter().enumerate().map(|(k, &(a, b))| if k + 1 < n && b > a && !text[a..b].ends_with(char::is_whitespace) { gap } else { 0.0 }).collect();
            let gaps: f32 = gap_l.iter().chain(&gap_r).sum();
            let nfull = full.iter().filter(|&&f| f).count() as f32;
            let row_w = text_w.max(img_total + gaps + min_seg * nfull).min(wide_w);
            let mut free = (row_w - img_total - gaps).max(0.0);
            let mut widths = vec![0.0f32; n];
            let mut order: Vec<usize> = (0..n).filter(|&k| full[k]).collect();
            order.sort_by(|&x, &y| nat[x].total_cmp(&nat[y]));
            let mut left = order.len();
            for &k in &order {
                let share = free / left as f32;
                let w = nat[k].min(share.max(min_seg.min(nat[k])));
                widths[k] = w.floor();
                free = (free - widths[k]).max(0.0);
                left -= 1;
            }
            let mut xs = vec![0.0f32; n];
            let mut img_x = Vec::new();
            let mut x = 0.0;
            for k in 0..n {
                if k > 0 {
                    img_x.push(x);
                    x += sizes[k - 1].0 as f32 + gap_l[k];
                }
                xs[k] = x;
                x += widths[k] + gap_r[k];
            }
            let mut seg_h = Vec::new();
            for (k, b) in bufs.iter_mut().enumerate() {
                if full[k] {
                    b.set_size(Some(widths[k].max(1.0)), None);
                    b.shape_until_scroll(fs, false);
                }
                seg_h.push(b.layout_runs().last().map(|r| r.line_top + r.line_height).unwrap_or(lh));
            }
            let img_h = sizes.iter().map(|s| s.1).max().unwrap_or(0) as f32;
            let h = (img_h + pad).max(seg_h.iter().cloned().fold(0.0, f32::max)).round();
            let mut segs = Vec::new();
            for (k, buffer) in bufs.into_iter().enumerate() {
                let hit_end = if k + 1 < n { img_x[k] } else { wide_w.max(row_w) };
                segs.push(ImgSeg { start: ranges[k].0, end: ranges[k].1, x: xs[k], y: ((h - seg_h[k]) / 2.0).round(), hit_end, buffer });
            }
            let mut imgs = Vec::new();
            for (j, im) in info.images.iter().enumerate() {
                let (w, ih) = sizes[j];
                imgs.push((self.inline_imgs.len(), img_x[j], ((h - ih as f32) / 2.0).round()));
                self.inline_imgs.push(InlineImg { line: i, start: im.start, end: im.end, path: im.path.clone(), w });
            }
            self.img_rows.push(ImgRow { line: i, h, w: row_w, segs, imgs, key });
        }
    }

    /// Posição do cursor `c` (x, topo, altura) nas coordenadas do texto,
    /// valendo também para as faixas de imagem.
    fn caret_xy(&self, c: Cursor) -> Option<(f32, f32, f32)> {
        let top = |line: usize| self.editor.with_buffer(|b| b.layout_runs().find(|r| r.line_i == line).map(|r| r.line_top));
        if let Some(row) = self.img_rows.iter().find(|r| r.line == c.line) {
            let seg = row.segs.iter().find(|s| c.index >= s.start && c.index <= s.end)?;
            let (x, y) = seg.buffer.cursor_position(&Cursor::new(0, c.index - seg.start))?;
            let h = seg.buffer.layout_runs().find(|r| r.line_top as i32 == y as i32).map(|r| r.line_height).unwrap_or(row.h);
            return Some((seg.x + x as f32, top(c.line)? + seg.y + y as f32, h));
        }
        self.editor.with_buffer(|b| {
            let runs: Vec<_> = b.layout_runs().filter(|r| r.line_i == c.line).collect();
            let run = runs.iter().find(|r| r.glyphs.last().is_none_or(|l| c.index <= l.end)).or(runs.last())?;
            let x = run
                .glyphs
                .iter()
                .find(|g| g.start >= c.index)
                .map(|g| g.x)
                .or_else(|| run.glyphs.last().map(|g| g.x + g.w))
                .unwrap_or(0.0);
            Some((x, run.line_top, run.line_height))
        })
    }

    /// Atributos base de uma linha (títulos maiores, cabeçalho de tabela em negrito).
    fn line_base(info: &md::LineInfo, font_px: f32) -> (Attrs<'static>, f32) {
        let mut base = Attrs::new().family(Family::SansSerif).color(WHITE).letter_spacing(tracking(font_px));
        let mut line_h = body_lh(font_px);
        match info.block {
            Block::Heading(l) => {
                let k = HEADING_SCALE[(l as usize - 1).min(5)];
                let fs = (font_px * k).round();
                line_h = heading_lh(fs);
                base = base.metrics(Metrics::new(fs, line_h)).weight(Weight::BOLD).letter_spacing(tracking(fs));
            }
            Block::Table if info.header => base = base.weight(Weight::BOLD),
            Block::TableSep => {
                line_h = (font_px * 0.5).round().max(4.0);
                base = base.metrics(Metrics::new(1.0, line_h));
            }
            _ => {}
        }
        (base, line_h)
    }

    /// Monta um sub-buffer por coluna de cada bloco `:::`.
    fn build_columns(&mut self, fs: &mut FontSystem, font_px: f32, cursor_line: usize, texts: &[String]) {
        let mut old = Reuse::new(std::mem::take(&mut self.columns).into_iter().flat_map(|b| b.cols).map(|c| (c.key, c)));
        let text_w = if self.editor_size.0 > 0.0 { self.editor_size.0 } else { 600.0 };
        let gap = (font_px * 1.4).round();
        let pad = (font_px * 0.5).round();
        let n = self.lines.len();
        let mut i = 0;
        while i < n {
            if self.lines[i].block != Block::ColStart {
                i += 1;
                continue;
            }
            let start = i;
            let mut j = i + 1;
            while j < n && !matches!(self.lines[j].block, Block::ColEnd | Block::ColStart) {
                j += 1;
            }
            let end = if j < n && self.lines[j].block == Block::ColEnd { j } else { j.saturating_sub(1).max(start) };
            let seps = (i + 1..j).filter(|&k| self.lines[k].block == Block::ColSep).count();
            let ncols = (seps + 1).min(md::MAX_COLS as usize);
            let gaps = gap * (ncols as f32 - 1.0);
            let base = (text_w - gaps).max(40.0 * ncols as f32);
            let max = (self.wide_w - gaps).max(base);
            let widths = col_widths(md::col_fence(&texts[start]).unwrap_or_default(), ncols, base, max);
            let mut cols = Vec::new();
            let mut cx = 0.0;
            let mut max_h: f32 = 0.0;
            for c in 0..ncols {
                let members: Vec<usize> = (i + 1..j).filter(|&k| self.lines[k].col == Some((start, c as u8)) && !self.lines[k].folded).collect();
                // Coluna sem linhas: intervalo vazio, nenhuma linha "pertence" a ela.
                let (first, last) = match (members.first(), members.last()) {
                    (Some(&f), Some(&l)) => (f, l),
                    _ => (usize::MAX, usize::MAX),
                };
                let colw = widths[c];
                let key = cache_key((
                    font_px.to_bits(),
                    colw.to_bits(),
                    members
                        .iter()
                        .map(|&k| (&texts[k], &self.lines[k].spans, self.lines[k].block, self.line_shift.get(k).copied().unwrap_or(0), k == cursor_line))
                        .collect::<Vec<_>>(),
                ));
                if let Some(mut col) = old.take(key) {
                    let h = col.buffer.layout_runs().last().map(|r| r.line_top + r.line_height).unwrap_or(body_lh(font_px));
                    max_h = max_h.max(h);
                    (col.first, col.last, col.map, col.x) = (first, last, members, cx);
                    cols.push(col);
                    cx += colw + gap;
                    continue;
                }
                let mut pieces: Vec<(String, Attrs<'static>)> = Vec::new();
                let default = Attrs::new().family(Family::SansSerif).color(WHITE);
                for (mi, &k) in members.iter().enumerate() {
                    if mi > 0 {
                        pieces.push(("\n".to_string(), default.clone()));
                    }
                    let info = &self.lines[k];
                    let (mut base, mut line_h) = Self::line_base(info, font_px);
                    let shift = self.line_shift.get(k).copied().unwrap_or(0);
                    if shift > 0 {
                        let fsize = match info.block {
                            Block::Heading(l) => (font_px * HEADING_SCALE[(l as usize - 1).min(5)]).round(),
                            _ => font_px,
                        };
                        line_h -= 2.0 * shift as f32;
                        base = base.metrics(Metrics::new(fsize, line_h));
                    }
                    let text = &texts[k];
                    let mut pos = 0;
                    for (r, f) in &info.spans {
                        if r.start > pos {
                            pieces.push((text[pos..r.start].to_string(), base.clone()));
                        }
                        pieces.push((text[r.start..r.end.min(text.len())].to_string(), attrs_for(base.clone(), *f, k == cursor_line, line_h)));
                        pos = r.end.min(text.len());
                    }
                    if pos < text.len() {
                        pieces.push((text[pos..].to_string(), base.clone()));
                    }
                    if text.is_empty() {
                        pieces.push((String::new(), base.clone()));
                    }
                }
                let mut buffer = Buffer::new(fs, Metrics::new(font_px, body_lh(font_px)));
                buffer.set_wrap(Wrap::WordOrGlyph);
                buffer.set_tab_width(4);
                buffer.set_size(Some(colw), None);
                buffer.set_rich_text(pieces.iter().map(|(t, a)| (t.as_str(), a.clone())), &default, Shaping::Advanced, None);
                buffer.shape_until_scroll(fs, false);
                let h = buffer.layout_runs().last().map(|r| r.line_top + r.line_height).unwrap_or(body_lh(font_px));
                max_h = max_h.max(h);
                cols.push(ColText { first, last, map: members, x: cx, w: colw, buffer, key });
                cx += colw + gap;
            }
            self.columns.push(ColBlock { start, end, height: max_h + pad * 2.0, gap, base, max, cols });
            i = j + 1;
        }
    }

    /// Tabelas fora de colunas: mede cada célula na fonte do corpo (Inter,
    /// algarismos tabulares), largura da coluna = célula mais larga + padding,
    /// números à direita salvo alinhamento declarado em `:---:`; se não cabe
    /// na medida, a fonte da tabela encolhe (até 55 %).
    fn build_tables(&mut self, fs: &mut FontSystem, font_px: f32, cursor: Cursor, texts: &[String]) {
        // Nada mudou nas tabelas (texto, cursor dentro delas, fonte, largura):
        // o layout atual continua valendo.
        let in_tbl = |l: &md::LineInfo| matches!(l.block, Block::Table | Block::TableSep) && l.col.is_none() && !l.folded;
        let key = cache_key((
            self.lines.iter().enumerate().filter(|(_, l)| in_tbl(l)).map(|(i, _)| (i, self.line_hashes.get(i).copied().unwrap_or(0))).collect::<Vec<_>>(),
            self.lines.get(cursor.line).filter(|l| in_tbl(l)).map(|_| (cursor.line, cursor.index)),
            font_px.to_bits(),
            self.wide_w.to_bits(),
            self.editor_size.0.to_bits(),
        ));
        if key == self.tables_key {
            return;
        }
        self.tables_key = key;
        let mut old = Reuse::new(std::mem::take(&mut self.tables).into_iter().flat_map(|t| t.rows).flat_map(|r| r.cells).map(|c| (c.key, c)));
        // Tabelas podem passar da medida do texto até a margem direita da janela.
        let text_w = if self.editor_size.0 > 0.0 { self.wide_w.max(self.editor_size.0) } else { 600.0 };
        let is_tbl = |l: &md::LineInfo| matches!(l.block, Block::Table | Block::TableSep) && l.col.is_none() && !l.folded;
        let n = self.lines.len();
        let mut i = 0;
        while i < n {
            if !is_tbl(&self.lines[i]) {
                i += 1;
                continue;
            }
            let start = i;
            let mut j = i;
            while j < n && is_tbl(&self.lines[j]) {
                j += 1;
            }
            let end = j - 1;
            i = j;
            // Células (intervalos crus) de cada linha e alinhamento declarado.
            let mut raw_rows: Vec<(usize, Vec<(usize, usize)>)> = Vec::new();
            let mut declared: Vec<Option<u8>> = Vec::new();
            for k in start..=end {
                let info = &self.lines[k];
                let text: &str = &texts[k];
                if info.block == Block::TableSep {
                    if declared.is_empty() {
                        declared = md::sep_align(text);
                    }
                    continue;
                }
                let p = &info.pipes;
                let mut cells = Vec::new();
                for c in 0..p.len() {
                    let cs = p[c] + 1;
                    let ce = if c + 1 < p.len() { p[c + 1] } else { text.len() };
                    if c + 1 == p.len() && text[cs.min(text.len())..].trim().is_empty() {
                        break;
                    }
                    let seg = &text[cs..ce];
                    let lead = seg.len() - seg.trim_start().len();
                    let trail = seg.len() - seg.trim_end().len();
                    let (a, b) = if lead + trail >= seg.len() { (cs + lead, cs + lead) } else { (cs + lead, ce - trail) };
                    cells.push((a, b));
                }
                raw_rows.push((k, cells));
            }
            let ncols = raw_rows.iter().map(|(_, c)| c.len()).max().unwrap_or(0);
            if ncols == 0 {
                continue;
            }
            let mut align = vec![0u8; ncols];
            for (c, a) in align.iter_mut().enumerate() {
                *a = match declared.get(c).copied().flatten() {
                    Some(v) => v,
                    None => {
                        let mut seen = false;
                        let numeric = raw_rows.iter().filter(|(k, _)| !self.lines[*k].header).all(|(k, cells)| {
                            cells.get(c).is_none_or(|&(a, b)| {
                                let t = &texts[*k][a..b];
                                if t.is_empty() {
                                    true
                                } else {
                                    seen = true;
                                    md::is_numeric_cell(t)
                                }
                            })
                        });
                        if numeric && seen { 2 } else { 0 }
                    }
                };
            }
            // Mede na fonte cheia; se não cabe, reconstrói menor.
            let mut font = font_px;
            for _attempt in 0..2 {
                let hpad = (font * CELL_PAD_X).round();
                let vpad = (font * CELL_PAD_Y).round();
                let mut rows: Vec<TableRow> = Vec::new();
                let mut col_w = vec![(font * CELL_MIN_W).round(); ncols];
                for (k, cells) in &raw_rows {
                    let info = &self.lines[*k];
                    let text: &str = &texts[*k];
                    let cursor_cell = (cursor.line == *k).then(|| cell_index(&info.pipes, cursor.index, cells.len().max(1)));
                    let mut out = Vec::new();
                    for (ci, &(a, b)) in cells.iter().enumerate() {
                        let editing = cursor_cell == Some(ci);
                        // `mono` da linha crua não vale na célula (só `code`).
                        let spans: Vec<(std::ops::Range<usize>, md::Flags)> = info
                            .spans
                            .iter()
                            .filter_map(|(r, f)| {
                                let (rs, re) = (r.start.max(a), r.end.min(b));
                                (rs < re).then(|| (rs - a..re - a, md::Flags { mono: f.code, ..*f }))
                            })
                            .collect();
                        let key = cache_key((&text[a..b], font.to_bits(), info.header, editing, &spans));
                        if let Some(mut cell) = old.take(key) {
                            cell.start = a;
                            cell.end = b;
                            col_w[ci] = col_w[ci].max(cell.w + 2.0 * hpad);
                            out.push(cell);
                            continue;
                        }
                        let lh = body_lh(font);
                        let mut base = Attrs::new().family(Family::SansSerif).color(WHITE).letter_spacing(tracking(font)).metrics(Metrics::new(font, lh));
                        if info.header {
                            base = base.weight(Weight::SEMIBOLD);
                        }
                        let mut list = AttrsList::new(&base);
                        for (r, f) in spans {
                            list.add_span(r, &attrs_for(base.clone(), f, editing, lh));
                        }
                        let mut buffer = Buffer::new(fs, Metrics::new(font, lh));
                        buffer.set_wrap(Wrap::None);
                        buffer.set_size(None, None);
                        buffer.set_text(&text[a..b], &base, Shaping::Advanced, None);
                        if let Some(l) = buffer.lines.get_mut(0) {
                            l.set_attrs_list(list);
                        }
                        buffer.shape_until_scroll(fs, false);
                        let w = buffer.layout_runs().map(|r| r.line_w).fold(0.0, f32::max).ceil();
                        col_w[ci] = col_w[ci].max(w + 2.0 * hpad);
                        out.push(TableCell { start: a, end: b, w, buffer, key });
                    }
                    rows.push(TableRow { line: *k, cells: out });
                }
                let total: f32 = col_w.iter().sum();
                if total > text_w && font == font_px {
                    font = (font_px * (text_w / total).clamp(0.55, 1.0) * 2.0).round() / 2.0;
                    // A medição na fonte cheia volta para o cache (a próxima vez a repete).
                    for c in rows.into_iter().flat_map(|r| r.cells) {
                        old.give(c.key, c);
                    }
                    continue;
                }
                let mut col_x = Vec::with_capacity(ncols);
                let mut x = 0.0;
                for w in &col_w {
                    col_x.push(x);
                    x += w;
                }
                self.tables.push(TableBlock {
                    start,
                    end,
                    w: total,
                    col_x,
                    col_w,
                    align: align.clone(),
                    row_h: body_lh(font) + 2.0 * vpad,
                    font,
                    hpad,
                    vpad,
                    rows,
                });
                break;
            }
        }
    }

}

/// Estilo de um trecho. Fora da linha em edição, marcadores (`**`, `#`, URL
/// de link…) ficam invisíveis e com largura ~0, como no Notion.
fn attrs_for(base: Attrs<'static>, f: md::Flags, editing: bool, line_h: f32) -> Attrs<'static> {
    let mut a = base;
    if f.cmarker || ((f.marker || f.url) && !editing) {
        // 1 px (menos que isso quebra a linha) com avanço anulado pelo letter-spacing.
        return a.metrics(Metrics::new(1.0, line_h)).letter_spacing(-0.6).color(TRANSPARENT);
    }
    if f.bold {
        a = a.weight(Weight::BOLD);
    }
    if f.italic {
        a = a.style(Style::Italic);
    }
    if f.code || f.mono {
        a = a.family(Family::Monospace);
    }
    if f.strike {
        a = a.strikethrough();
    }
    if f.underline {
        a = a.underline(UnderlineStyle::Single);
    }
    let color = if f.hidden {
        TRANSPARENT
    } else if f.marker {
        MARKER
    } else if let Some(c) = f.color {
        rgb((c >> 16) as u8, (c >> 8) as u8, c as u8)
    } else if f.dim || f.url {
        DIM
    } else if f.code {
        white(0xd9)
    } else {
        WHITE
    };
    a.color(color)
}

// =====================================================================
// Estado da interface (tudo que o desenho precisa, sem objetos Wayland).
// =====================================================================

#[derive(Default)]
struct Hits {
    list_btn: Rect,
    new_btn: Rect,
    trash_btn: Rect,
    close_btn: Rect,
    header: Rect,
    editor: Rect,
    /// Origem (x, y) da coluna de texto na tela.
    text_origin: (i32, i32),
    panel: Rect,
    rows: Vec<(Rect, usize)>,
    tabs: Vec<(Rect, usize)>,
    tab_closes: Vec<(Rect, usize)>,
    /// (retângulo, linha, índice do `[`)
    checkboxes: Vec<(Rect, usize, usize)>,
    /// (retângulo, linha, índice do `▸`/`▾`)
    toggles: Vec<(Rect, usize, usize)>,
    /// Timers de tarefas `⏱ 25m`: (retângulo, linha).
    timers: Vec<(Rect, usize)>,
    /// (retângulo na tela, bloco, coluna)
    cols: Vec<(Rect, usize, usize)>,
    /// Divisores arrastáveis: (área de arraste, bloco, coluna à direita).
    col_divs: Vec<(Rect, usize, usize)>,
    cells: Vec<CellHit>,
    segs: Vec<SegHit>,
    images: Vec<ImgHit>,
    /// Área de cada página visível (para clicar e rolar nela).
    pages: Vec<(Rect, usize)>,
    /// Alças da borda direita das páginas.
    /// Bordas direitas das páginas: (alça, índice da página).
    page_grips: Vec<(Rect, usize)>,
    /// Botão "+" depois da última página.
    page_add: Rect,
    /// Desenhos da página atual: área na tela, linha da cerca, px por unidade.
    draws: Vec<(Rect, usize, f32)>,
    /// Botões da barra e do painel do desenho em edição.
    draw_btns: Vec<(Rect, DrawBtn)>,
    /// Barra e painel do desenho em edição (cliques ali não desenham).
    draw_panels: Vec<Rect>,
    /// Linhas arrastáveis da página atual: (linha, topo, base, altura da 1ª fileira).
    line_rows: Vec<(usize, i32, i32, i32)>,
    /// Alça ⠿ da linha sob o mouse: (área, linha).
    line_grip: Option<(Rect, usize)>,
    /// Barras de rolagem: horizontal (entre páginas) e vertical (página atual).
    hbar: Option<ScrollBar>,
    vbar: Option<ScrollBar>,
    /// Lixeiras das páginas (a primeira não tem): (botão, página).
    page_trash: Vec<(Rect, usize)>,
}

/// Barra de rolagem desenhada: trilho, alça, tamanho total e da vista (px).
#[derive(Clone, Copy)]
struct ScrollBar {
    track: Rect,
    thumb: Rect,
    total: f32,
    view: f32,
}

impl ScrollBar {
    /// Posição de rolagem (px) para a alça com o início em `p` (coordenada
    /// no eixo da barra).
    fn pos_at(&self, p: i32, vertical: bool) -> f32 {
        let (t0, tlen, hlen) = if vertical { (self.track.y, self.track.h, self.thumb.h) } else { (self.track.x, self.track.w, self.thumb.w) };
        let frac = ((p - t0) as f32 / (tlen - hlen).max(1) as f32).clamp(0.0, 1.0);
        frac * (self.total - self.view).max(0.0)
    }
}

/// Arraste de uma barra de rolagem: qual e onde a alça foi agarrada.
#[derive(Clone, Copy)]
struct BarDrag {
    vertical: bool,
    grab: i32,
}

/// Arraste de linhas pela alça ⠿: linhas `a..=b` (a linha e o que está
/// recuado sob ela) vão para antes da linha `gap`, com recuo `indent`.
struct LineDrag {
    a: usize,
    b: usize,
    target: Option<(usize, usize)>,
    /// Indicador de onde cai: (x, y, largura).
    bar: Option<(i32, i32, i32)>,
    /// Onde o arraste começou (sem mexer, o clique abre o menu da linha).
    start: (i32, i32),
    moved: bool,
}

/// Botões da barra de ferramentas e do painel de propriedades do desenho.
#[derive(Clone, Copy, PartialEq, Debug)]
enum DrawBtn {
    Tool(draw::Tool),
    Lock,
    Done,
    DeleteBlock,
    Stroke(u32),
    Bg(Option<u32>),
    Fill(draw::Fill),
    Width(f32),
    Dash(draw::Dash),
    Round(bool),
    Start(draw::Head),
    End(draw::Head),
    Font(f32),
    Opacity(u8),
    Front,
    Back,
    Dup,
    Del,
}

/// Desenho em edição: aba, página e o editor (ferramenta, seleção, arraste).
struct DrawEdit {
    tab: usize,
    page: usize,
    ed: draw::Editor,
}

/// Cor de destaque do desenho (seleção, ferramenta ativa).
const DRAW_ACCENT: u32 = 0x8f8cf0;

enum Deco {
    Tri { rect: Rect, open: bool, line: usize, idx: usize },
    Rect { x: i32, y: i32, w: i32, h: i32, r: i32, c: Color },
    Line { x0: i32, y0: i32, x1: i32, y1: i32, t: i32, c: Color },
    Check { rect: Rect, checked: bool, line: usize, idx: usize },
    /// Timer `⏱ 25m`: área clicável e trilho de progresso sob o texto
    /// (`frac`: parte já corrida; `running`: rodando ou pausado).
    Timer { rect: Rect, line: usize, track: (i32, i32, i32), frac: Option<f32>, running: bool },
    /// Régua `___`: altura (y) e espessura; desenhada depois de todas as páginas.
    FullRule { y: i32, t: i32 },
}

struct Ui {
    font_system: FontSystem,
    swash: SwashCache,
    fonts_full: bool,
    /// Banco completo do sistema sendo carregado em 2º plano.
    fonts_loading: bool,
    /// Caracteres já confirmados nas fontes curadas.
    font_probe: HashSet<char>,
    tabs: Vec<Tab>,
    active: usize,
    width: u32,
    height: u32,
    scale: i32,
    zoom: i32,
    csd: bool,
    focused: bool,
    cursor_visible: bool,
    hover: (i32, i32),
    hits: Hits,
    /// Divisor de colunas sob o mouse (bloco, coluna à direita).
    col_hover: Option<(usize, usize)>,
    /// Arraste de um divisor de colunas em andamento.
    col_drag: Option<ColDrag>,
    /// Largura padrão das páginas (em da fonte do corpo); cada página pode
    /// ter a sua (`Page::em`, gravada por nota em `larguras`).
    page_em: f32,
    ctx: Option<Ctx>,
    /// Arraste da borda da página: (x inicial, largura inicial em px, página).
    page_drag: Option<(i32, f32, usize)>,
    /// Página cuja borda direita está sob o mouse.
    page_hover: Option<usize>,
    /// Linha sob o mouse (mostra a alça ⠿ para arrastá-la).
    line_hover: Option<usize>,
    line_drag: Option<LineDrag>,
    bar_drag: Option<BarDrag>,
    /// Lixeira de página clicada uma vez (pede confirmação): (página, quando).
    page_trash_armed: Option<(usize, Instant)>,
    /// Imagem selecionada (linha, início do marcador): borda fina, sem cursor de texto.
    img_sel: Option<(usize, usize)>,
    /// Imagem sob o mouse (mesma chave).
    img_hover: Option<(usize, usize)>,
    img_ghost: Option<ImgGhost>,
    traced: bool,
    prof: Option<Prof>,
    labels: Vec<(LabelKey, Buffer)>,
    /// Aba para a qual a memória foi aparada pela última vez (`trim_memory`).
    mem_tab: usize,
    /// Desenho em edição.
    draw_ed: Option<DrawEdit>,
    /// Ferramenta, estilo e trava da última edição de desenho (voltam na próxima).
    draw_last: Option<(draw::Tool, draw::Style, bool)>,
    /// Textos de desenhos já moldados: (chave, buffer, largura).
    draw_texts: Vec<(u64, Buffer, f32)>,
    glyphs: Option<Glyphs>,
    images: ImageCache,

    store: Store,

    list_open: bool,
    notes: Vec<NoteMeta>,
    filtered: Vec<usize>,
    query: String,
    list_sel: usize,
    list_top: usize,
    picker: Option<Picker>,
    slash: Option<Slash>,
}

impl Ui {
    fn font_px(&self) -> f32 {
        self.zoom as f32 * self.scale as f32
    }

    /// Largura (px) e início (px, desde a primeira) de cada página da aba
    /// atual, para uma área de texto de `avail` px.
    fn page_layout(&self, avail: i32) -> (Vec<i32>, Vec<i32>) {
        let fp = self.font_px();
        let gap = (fp * PAGE_GAP_EM).round() as i32;
        let min = self.px(40.0);
        let widths: Vec<i32> = self.tab().pages.iter().map(|p| ((p.em.unwrap_or(self.page_em) * fp).round() as i32).min(avail).max(min)).collect();
        let mut lefts = Vec::with_capacity(widths.len());
        let mut x = 0;
        for w in &widths {
            lefts.push(x);
            x += w + gap;
        }
        (widths, lefts)
    }

    /// Fundo em uso (RRGGBBAA): o da roda enquanto ela escolhe o fundo.
    fn bg(&self) -> u32 {
        match &self.picker {
            Some(p) if p.bg => p.typed_rgba().unwrap_or_else(|| p.rgba()),
            _ => self.tab().bg,
        }
    }

    /// O quadro tem transparência (fundo não opaco, ou escolhendo o fundo:
    /// assim arrastar a opacidade não troca a região opaca a cada movimento).
    fn wants_alpha(&self) -> bool {
        self.bg() & 0xff != 0xff || self.picker.as_ref().is_some_and(|p| p.bg)
    }

    fn tab(&self) -> &Tab {
        &self.tabs[self.active]
    }

    fn tab_mut(&mut self) -> &mut Tab {
        let i = self.active;
        &mut self.tabs[i]
    }

    /// Editor da aba ativa junto com o sistema de fontes (campos distintos).
    /// Fontes + página em edição da aba ativa.
    fn ed(&mut self) -> (&mut FontSystem, &mut Page) {
        let Ui { font_system, tabs, active, .. } = self;
        let tab = &mut tabs[*active];
        let cur = tab.cur;
        (font_system, &mut tab.pages[cur])
    }

    /// Reaplica estilos na aba ativa (fontes, imagens e zoom atuais).
    fn restyle_active(&mut self) {
        let fp = self.font_px();
        let Ui { font_system, images, tabs, active, .. } = self;
        tabs[*active].restyle(font_system, images, fp);
    }

    /// Divisor de colunas a realçar: o que está sendo arrastado ou sob o mouse.
    fn col_div_active(&self) -> Option<(usize, usize)> {
        self.col_drag.as_ref().map(|d| (d.bi, d.ci)).or(self.col_hover)
    }

    fn new_tab(&mut self) -> usize {
        let fp = self.font_px();
        let t = Tab::new(&mut self.font_system, fp);
        self.tabs.push(t);
        self.tabs.len() - 1
    }

    /// Abre `path` (ou nota nova com `None`) numa aba: reutiliza uma aba
    /// vazia, ou a que já tem a nota, senão cria.
    fn open_in_tab(&mut self, path: Option<PathBuf>) {
        if let Some(p) = &path {
            if let Some(i) = self.tabs.iter().position(|t| t.path.as_ref() == Some(p)) {
                self.active = i;
                return;
            }
        }
        let i = if !self.tabs.is_empty() && self.tab().is_empty_new() { self.active } else { self.new_tab() };
        self.active = i;
        let text = path.as_deref().and_then(|p| self.store.read(p).ok()).unwrap_or_default();
        let mtime = path.as_deref().and_then(|p| std::fs::metadata(p).ok()).and_then(|m| m.modified().ok());
        let fp = self.font_px();
        let bg = path.as_deref().map_or(store::DEFAULT_BG, |p| self.store.bg_of(p));
        let ems = path.as_deref().map_or_else(Vec::new, |p| self.store.widths_of(p));
        let Ui { font_system, images, tabs, .. } = self;
        let tab = &mut tabs[i];
        tab.load(&text, font_system, images, fp);
        tab.disk_mtime = mtime;
        tab.bg = bg;
        tab.set_ems(ems);
        tab.path = path;
        tab.status = match mtime {
            Some(t) => format!("salvo · {}", store::fmt_date(t)),
            None => "nova nota".to_string(),
        };
    }

    fn close_tab(&mut self, i: usize) {
        if i >= self.tabs.len() {
            return;
        }
        self.tabs[i].save(&self.store);
        self.tabs.remove(i);
        if self.tabs.is_empty() {
            self.new_tab();
        }
        if self.active >= self.tabs.len() {
            self.active = self.tabs.len() - 1;
        } else if i < self.active {
            self.active -= 1;
        }
        self.persist_state();
    }

    fn save_all(&mut self) {
        let mut any = false;
        for t in &mut self.tabs {
            any |= t.save(&self.store);
        }
        if any {
            self.persist_state();
        }
    }

    fn persist_state(&self) {
        let name = |p: &Option<PathBuf>| p.as_ref().and_then(|p| p.file_name()).and_then(|n| n.to_str()).map(str::to_string);
        let tabs: Vec<String> = self.tabs.iter().filter_map(|t| name(&t.path)).collect();
        let last = name(&self.tab().path);
        self.store.save_state(&State {
            last,
            tabs,
            active: self.active,
            width: self.width,
            height: self.height,
            zoom: self.zoom,
            page_em: self.page_em,
        });
    }

    fn set_zoom(&mut self, z: i32) {
        self.zoom = z.clamp(ZOOM_MIN, ZOOM_MAX);
        self.persist_state();
    }

    /// Alinha as colunas de todos os blocos de tabela da aba ativa, exceto a
    /// linha `except` (onde o usuário está digitando). Devolve se alterou.
    fn format_tables(&mut self, except: Option<usize>) -> bool {
        let (_, tab) = self.ed();
        let texts = tab.line_texts();
        let is_table = |i: usize| matches!(tab.lines.get(i).map(|l| l.block), Some(Block::Table | Block::TableSep));
        let mut any = false;
        let mut touched = Vec::new();
        let mut i = 0;
        while i < texts.len() {
            if !is_table(i) {
                i += 1;
                continue;
            }
            let mut j = i;
            while j < texts.len() && is_table(j) {
                j += 1;
            }
            let block: Vec<&str> = texts[i..j].iter().map(String::as_str).collect();
            let key = cache_key(&block);
            if tab.tables_fmt.contains(&key) {
                i = j;
                continue;
            }
            let formatted = md::format_table(&block);
            if formatted.iter().zip(&block).all(|(a, b)| a == b) {
                if tab.tables_fmt.len() > 4096 {
                    tab.tables_fmt.clear();
                }
                tab.tables_fmt.insert(key);
                i = j;
                continue;
            }
            tab.editor.start_change();
            for (k, new) in formatted.iter().enumerate() {
                let li = i + k;
                if Some(li) == except || *new == texts[li] {
                    continue;
                }
                tab.editor.delete_range(Cursor::new(li, 0), Cursor::new(li, texts[li].len()));
                tab.editor.insert_at(Cursor::new(li, 0), new, None);
                touched.push(li);
                any = true;
            }
            if let Some(ch) = tab.editor.finish_change() {
                if !ch.items.is_empty() {
                    tab.undo.record(ch, false);
                }
            }
            i = j;
        }
        // Linhas reescritas voltam com o estilo padrão: refazer o estilo delas.
        for li in touched {
            if let Some(k) = tab.attr_keys.get_mut(li) {
                *k = 0;
            }
        }
        any
    }

    /// As fontes curadas (Noto) cobrem latim, grego, cirílico, símbolos,
    /// matemática e emoji. O banco completo do sistema (centenas de arquivos,
    /// ~45 ms de CPU) só é carregado se aparecer um caractere que nenhuma
    /// fonte curada tem (CJK, árabe, hebraico, índico…).
    fn text_needs_full_fonts(&mut self, text: &str) -> bool {
        if self.fonts_full || self.fonts_loading {
            return false;
        }
        let mut ids: Option<Vec<fontdb::ID>> = None;
        for c in text.chars() {
            if c.is_ascii() || c.is_whitespace() || is_format_char(c) || self.font_probe.contains(&c) {
                continue;
            }
            let ids = ids.get_or_insert_with(|| self.font_system.db().faces().map(|f| f.id).collect());
            let covered = ids.iter().any(|&id| {
                self.font_system
                    .get_font(id, fontdb::Weight::NORMAL)
                    .map(|f| f.as_swash().charmap().map(c) != 0)
                    .unwrap_or(false)
            });
            if !covered {
                return true;
            }
            self.font_probe.insert(c);
        }
        false
    }

    // ---------- lista ----------

    fn open_list(&mut self) {
        self.notes = self.store.list();
        self.query.clear();
        self.list_open = true;
        self.refilter();
        if let Some(cur) = &self.tab().path {
            if let Some(pos) = self.filtered.iter().position(|&i| &self.notes[i].path == cur) {
                self.list_sel = pos;
            }
        }
    }

    fn refilter(&mut self) {
        let q = self.query.to_lowercase();
        let words: Vec<&str> = q.split_whitespace().collect();
        self.filtered = (0..self.notes.len())
            .filter(|&i| words.iter().all(|w| self.notes[i].haystack.contains(w)))
            .collect();
        self.list_sel = 0;
        self.list_top = 0;
    }

    fn list_move(&mut self, delta: i32) {
        if self.filtered.is_empty() {
            return;
        }
        let n = self.filtered.len() as i32;
        self.list_sel = (self.list_sel as i32 + delta).rem_euclid(n) as usize;
    }

    fn selected_note_path(&self) -> Option<PathBuf> {
        self.filtered.get(self.list_sel).map(|&i| self.notes[i].path.clone())
    }

    // ---------- desenho ----------

    fn px(&self, v: f32) -> i32 {
        (v * self.scale as f32).round() as i32
    }

    fn make_text(&mut self, text: &str, size: f32, weight: Weight, max_w: Option<f32>) -> Buffer {
        let s = self.scale as f32;
        let mut b = Buffer::new(&mut self.font_system, Metrics::new(size * s, (size * s * UI_LEADING).round()));
        b.set_size(max_w, None);
        b.set_wrap(Wrap::None);
        b.set_ellipsize(ELLIPSIZE);
        let attrs = Attrs::new().family(Family::SansSerif).weight(weight).letter_spacing(tracking(size * s));
        b.set_text(text, &attrs, Shaping::Advanced, None);
        b.shape_until_scroll(&mut self.font_system, false);
        b
    }

    fn text_width(b: &Buffer) -> f32 {
        b.layout_runs().map(|r| r.line_w).fold(0.0, f32::max)
    }

    /// Texto numa linha; `align`: 0 = esquerda, 1 = centro, 2 = direita. Devolve a largura.
    /// Os rótulos moldados ficam num cache pequeno: títulos de abas, status e
    /// dicas mudam raramente e não precisam ser re-moldados a cada quadro.
    #[allow(clippy::too_many_arguments)]
    fn label(&mut self, canvas: &mut Canvas, text: &str, x: i32, cy: i32, size: f32, weight: Weight, color: Color, align: u8, max_w: Option<f32>) -> i32 {
        let key = LabelKey { text: text.to_string(), size: size.to_bits(), weight: weight.0, max_w: max_w.map(f32::to_bits), scale: self.scale };
        let idx = match self.labels.iter().position(|(k, _)| *k == key) {
            Some(i) => i,
            None => {
                let b = self.make_text(text, size, weight, max_w);
                if self.labels.len() >= LABEL_CACHE {
                    self.labels.remove(0);
                }
                self.labels.push((key, b));
                self.labels.len() - 1
            }
        };
        let lh = (size * self.scale as f32 * UI_LEADING).round() as i32;
        let Ui { labels, font_system, swash, .. } = self;
        let b = &labels[idx].1;
        let w = Self::text_width(b).ceil() as i32;
        let x0 = match align {
            1 => x - w / 2,
            2 => x - w,
            _ => x,
        };
        let mut r = FastRenderer { canvas, fs: font_system, cache: swash, ox: x0, oy: cy - lh / 2 };
        render_buffer(b, &mut r, color);
        w
    }

    fn icon_button(&mut self, canvas: &mut Canvas, r: Rect, kind: u8) {
        let hovered = r.contains(self.hover.0, self.hover.1);
        if hovered {
            canvas.rounded_rect(r.x, r.y, r.w, r.h, self.px(RADIUS), HOVER);
        }
        let c = if hovered { WHITE } else { ICON };
        let t = self.px(STROKE).max(1);
        let cx = r.x + r.w / 2;
        let cy = r.y + r.h / 2;
        let half = self.px(ICON_HALF);
        match kind {
            0 => {
                for i in -1..=1 {
                    let y = cy + i * self.px(6.0) - t / 2;
                    canvas.rect(cx - half, y, half * 2, t, c);
                }
            }
            1 => {
                canvas.rect(cx - half, cy - t / 2, half * 2, t, c);
                canvas.rect(cx - t / 2, cy - half, t, half * 2, c);
            }
            2 => {
                let top = cy - half;
                canvas.rect(cx - half, top + self.px(2.0), half * 2, t, c);
                canvas.rect(cx - self.px(3.0), top, self.px(6.0), t, c);
                let by = top + self.px(5.0);
                let bh = half * 2 - self.px(5.0);
                let bw = half * 2 - self.px(4.0);
                canvas.rect(cx - bw / 2, by, t, bh, c);
                canvas.rect(cx + bw / 2 - t, by, t, bh, c);
                canvas.rect(cx - bw / 2, by + bh - t, bw, t, c);
            }
            _ => {
                let d = self.px(5.0);
                canvas.line(cx - d, cy - d, cx + d, cy + d, t, c);
                canvas.line(cx + d, cy - d, cx - d, cy + d, t, c);
            }
        }
    }

    fn paint(&mut self, canvas: &mut Canvas) {
        if self.mem_tab != self.active {
            self.mem_tab = self.active;
            self.trim_memory(false);
        }
        let t = |ui: &Ui, l: &str| if !ui.traced { trace(l) };
        t(self, "paint: início");
        let mut pt = Instant::now();
        let w = canvas.w;
        let h = canvas.h;
        let header_h = self.px(HEADER_H);
        let footer_h = self.px(FOOTER_H);
        let bg = color_of(self.bg());
        canvas.fill(bg);

        // ---- cabeçalho: botões + abas ----
        canvas.rect(0, header_h - 1, w, 1, LINE);
        let bsz = self.px(BUTTON);
        let by = (header_h - bsz) / 2;
        let gap = self.px(SP2);
        let mut x = self.px(SP2);
        let list_btn = Rect::new(x, by, bsz, bsz);
        x += bsz + gap;
        let new_btn = Rect::new(x, by, bsz, bsz);
        x += bsz + gap * 2;
        let mut rx = w - self.px(SP2) - bsz;
        let close_btn = if self.csd {
            let r = Rect::new(rx, by, bsz, bsz);
            rx -= bsz + gap;
            r
        } else {
            Rect::default()
        };
        let trash_btn = Rect::new(rx, by, bsz, bsz);
        self.icon_button(canvas, list_btn, 0);
        self.icon_button(canvas, new_btn, 1);
        self.icon_button(canvas, trash_btn, 2);
        if self.csd {
            self.icon_button(canvas, close_btn, 3);
        }
        let (tabs, tab_closes) = self.paint_tabs(canvas, x, rx - gap * 2, header_h);
        t(self, "paint: cabeçalho+abas");
        prof_add(&mut self.prof, P_HEADER, pt);
        pt = Instant::now();

        // ---- editor ----
        let editor = Rect::new(0, header_h, w, h - header_h - footer_h);
        let ml = self.px(TEXT_MARGIN_X);
        let mt = self.px(TEXT_MARGIN_TOP);
        let font_px = self.font_px();
        // Largura de cada página (a própria ou a padrão; ajustável arrastando a
        // borda direita). `lefts[i]`: início da página i desde a primeira.
        let page_gap = (font_px * PAGE_GAP_EM).round() as i32;
        let (widths, lefts) = self.page_layout(editor.w - 2 * ml);
        let cur_w = widths[self.tab().cur.min(widths.len() - 1)];
        let text_h = (editor.h - mt).max(self.px(20.0)) as f32;
        let line_height = body_lh(font_px) as i32;
        let (zoom, scale) = (self.zoom, self.scale);
        let focused = self.focused && self.cursor_visible && !self.list_open && self.draw_ed.is_none();
        let cursor_w = self.px(2.0).max(1);
        let ox_base = editor.x + ml;
        let mut line_rows: Vec<(usize, i32, i32, i32)> = Vec::new();
        let mut line_x = ox_base;
        let mut cur_vm = (0.0f32, 0.0f32, 0.0f32);
        let mut page_trash: Vec<(Rect, usize)> = Vec::new();
        let oy = editor.y + mt;
        // Rolagem horizontal entre páginas: limitada e seguindo a página atual.
        let hs = {
            let view = (editor.w - 2 * ml).max(1);
            let tab = &mut self.tabs[self.active];
            let total = lefts.last().copied().unwrap_or(0) + widths.last().copied().unwrap_or(0);
            if std::mem::take(&mut tab.center) {
                tab.reveal = false;
                let l = lefts[tab.cur.min(lefts.len() - 1)];
                tab.hscroll = (l + cur_w / 2 - view / 2) as f32;
            }
            if std::mem::take(&mut tab.reveal) {
                let l = lefts[tab.cur.min(lefts.len() - 1)];
                let r = l + cur_w;
                if (l as f32) < tab.hscroll {
                    tab.hscroll = l as f32;
                } else if r as f32 > tab.hscroll + view as f32 {
                    tab.hscroll = (r - view) as f32;
                }
            }
            tab.hscroll = tab.hscroll.clamp(0.0, (total - view).max(0) as f32);
            tab.hscroll.round() as i32
        };
        let ox = ox_base + lefts[self.tab().cur.min(lefts.len() - 1)] - hs;
        let mut page_rects: Vec<(Rect, usize)> = Vec::new();
        let mut page_grips: Vec<(Rect, usize)> = Vec::new();
        let grip_hot = self.page_drag.map(|d| d.2).or(self.page_hover);
        let mut checkboxes = Vec::new();
        let mut timers = Vec::new();
        let mut toggles = Vec::new();
        let mut cols = Vec::new();
        let mut col_divs = Vec::new();
        let mut cells = Vec::new();
        let mut img_hits = Vec::new();
        let mut seg_hits: Vec<SegHit> = Vec::new();
        let mut full_rules: Vec<(i32, i32)> = Vec::new();
        let mut draw_places: Vec<(usize, usize, Rect)> = Vec::new();
        let div_active = self.col_div_active();
        {
            let Ui { font_system, swash, tabs, active, traced, images, prof, img_sel, img_hover, img_ghost, hover, .. } = self;
            let traced_flag = traced;
            let note = &mut tabs[*active];
            let (cur_page, npages) = (note.cur, note.pages.len());
            let focused_any = focused;
            for pi in 0..npages {
            let ox = ox_base + lefts[pi] - hs;
            let text_w = widths[pi] as f32;
            if ox > editor.right() || ox + text_w as i32 + page_gap < editor.x {
                continue;
            }
            let is_cur = pi == cur_page;
            let focused = focused_any && is_cur;
            let marks = (checkboxes.len(), toggles.len(), cols.len(), col_divs.len(), cells.len(), img_hits.len(), seg_hits.len(), timers.len());
            let tab: &mut Page = &mut note.pages[pi];
            if tab.metrics_key != (zoom, scale) {
                tab.metrics_key = (zoom, scale);
                tab.editor.with_buffer_mut(|b| b.set_metrics(Metrics::new(font_px, body_lh(font_px))));
                tab.restyle(font_system, images, font_px);
            }
            // Tabelas e imagens podem passar da página só na última (até a margem).
            let wide_w = if pi + 1 < npages { text_w } else { (editor.w - 2 * ml - lefts[pi]).max(text_w as i32) as f32 };
            if tab.editor_size != (text_w, text_h) || tab.wide_w != wide_w {
                tab.editor_size = (text_w, text_h);
                tab.wide_w = wide_w;
                tab.editor.with_buffer_mut(|b| b.set_size(Some(text_w), Some(text_h)));
                tab.restyle(font_system, images, font_px);
            }
            tab.editor.shape_as_needed(font_system, true);
            if !*traced_flag { trace("paint: shaping"); }
            prof_add(prof, P_SHAPE, pt);
            pt = Instant::now();
            canvas.set_clip(editor);
            {
                let mut r = FastRenderer { canvas, fs: font_system, cache: swash, ox, oy };
                render_editor(&tab.editor, &tab.line_shift, &mut r, WHITE, SELECTION);
            }
            if !*traced_flag { trace("paint: glifos desenhados"); }
            prof_add(prof, P_GLYPHS, pt);
            pt = Instant::now();
            let all: Vec<&md::LineInfo> = tab.lines.iter().collect();
            // Régua `___`: de margem a margem da janela, por cima das outras páginas.
            let full = ((editor.x + ml - ox) as f32, (editor.right() - ml - ox) as f32);
            let row_lines: Vec<usize> = tab.img_rows.iter().map(|r| r.line).collect();
            let decos = tab.editor.with_buffer(|b| collect_decos(b, &all, font_px, text_w, scale, &[], &tab.line_shift, &row_lines, full));
            for d in &decos {
                if let Deco::FullRule { y, t } = *d {
                    full_rules.push((oy + y, t));
                }
            }
            draw_decos(canvas, decos, ox, oy, &mut checkboxes, &mut toggles, &mut timers);
            // ---- colunas: sub-buffers no espaço da linha `:::` ----
            let sel = tab.editor.selection_bounds();
            let cursor = tab.editor.cursor();
            let block_tops: Vec<(usize, i32)> = tab.editor.with_buffer(|b| {
                b.layout_runs().filter(|r| tab.lines.get(r.line_i).is_some_and(|l| l.block == Block::ColStart)).map(|r| (r.line_i, r.line_top as i32)).collect()
            });
            let pad = (font_px * 0.5).round() as i32;
            for (bi, block) in tab.columns.iter_mut().enumerate() {
                let Some(&(_, top)) = block_tops.iter().find(|(l, _)| *l == block.start) else { continue };
                let y0 = oy + top + pad;
                let inner_h = block.height as i32 - 2 * pad;
                let ncols = block.cols.len();
                let block_gap = block.gap as i32;
                for (ci, col) in block.cols.iter_mut().enumerate() {
                    let x0 = ox + col.x as i32;
                    let rect = Rect::new(x0, y0, col.w as i32, inner_h);
                    canvas.set_clip(rect.intersect(&editor));
                    if ci > 0 {
                        let gx = x0 - block_gap / 2;
                        let hot = div_active == Some((bi, ci));
                        canvas.set_clip(editor);
                        if hot {
                            canvas.rect(gx - 1, y0, 3, inner_h, DIM);
                        } else {
                            canvas.rect(gx, y0, 1, inner_h, LINE);
                        }
                        canvas.set_clip(rect.intersect(&editor));
                        col_divs.push((Rect::new(gx - COL_GRIP, y0, 2 * COL_GRIP + 1, inner_h), bi, ci));
                    }
                    if let Some((s, e)) = sel {
                        if s.line <= col.last && e.line >= col.first && !col.map.is_empty() {
                            let n_sub = col.map.len();
                            let cs = match col.map.iter().position(|&m| m >= s.line) {
                                Some(k) if col.map[k] == s.line => Cursor::new(k, s.index),
                                Some(k) => Cursor::new(k, 0),
                                None => Cursor::new(n_sub - 1, usize::MAX / 2),
                            };
                            let ce = match col.map.iter().rposition(|&m| m <= e.line) {
                                Some(k) if col.map[k] == e.line => Cursor::new(k, e.index),
                                Some(k) => Cursor::new(k, usize::MAX / 2),
                                None => Cursor::new(0, 0),
                            };
                            for run in col.buffer.layout_runs() {
                                for (hx, hw) in run.highlight(cs, ce) {
                                    canvas.rect(x0 + hx as i32, y0 + run.line_top as i32, hw.max(1.0) as i32, run.line_height as i32, SELECTION);
                                }
                            }
                        }
                    }
                    {
                        let mut r = FastRenderer { canvas, fs: font_system, cache: swash, ox: x0, oy: y0 };
                        let (shift, map) = (&tab.line_shift, &col.map);
                        render_buffer_shifted(&col.buffer, &mut r, WHITE, |sub| map.get(sub).and_then(|&m| shift.get(m)).copied().unwrap_or(0));
                    }
                    if !col.map.is_empty() {
                        let infos: Vec<&md::LineInfo> = col.map.iter().map(|&m| &tab.lines[m]).collect();
                        let decos = collect_decos(&col.buffer, &infos, font_px, col.w, scale, &col.map, &tab.line_shift, &[], (0.0, col.w));
                        draw_decos(canvas, decos, x0, y0, &mut checkboxes, &mut toggles, &mut timers);
                        if let (true, Some(sl)) = (focused, col.sub_line(cursor.line)) {
                            let sub = Cursor::new(sl, cursor.index);
                            if let Some((cx, cy)) = col.buffer.cursor_position(&sub) {
                                let lh = col.buffer.layout_runs().find(|r| r.line_i == sub.line).map(|r| r.line_height as i32).unwrap_or(line_height);
                                let dy = tab.line_shift.get(cursor.line).copied().unwrap_or(0);
                                canvas.rect(x0 + cx as i32, y0 + cy as i32 + dy, cursor_w, lh, WHITE);
                            }
                        }
                    }
                    cols.push((rect, bi, ci));
                    if ci + 1 == ncols {
                        // Borda direita: alça invisível até o hover.
                        let gx = x0 + col.w as i32 + block_gap / 2;
                        if div_active == Some((bi, ci + 1)) {
                            canvas.set_clip(editor);
                            canvas.rect(gx - 1, y0, 3, inner_h, DIM);
                        }
                        col_divs.push((Rect::new(gx - COL_GRIP, y0, 2 * COL_GRIP + 1, inner_h), bi, ci + 1));
                    }
                }
                canvas.set_clip(editor);
            }
            // ---- tabelas: células proporcionais no espaço das linhas `|` ----
            let row_tops: Vec<(usize, i32)> = tab.editor.with_buffer(|b| {
                b.layout_runs()
                    .filter(|r| tab.lines.get(r.line_i).is_some_and(|l| l.block == Block::Table && l.col.is_none()))
                    .map(|r| (r.line_i, r.line_top as i32))
                    .collect()
            });
            for (bi, tb) in tab.tables.iter_mut().enumerate() {
                let tw = tb.w as i32;
                let (hpad, vpad, rh) = (tb.hpad as i32, tb.vpad as i32, tb.row_h as i32);
                let cur_lh = body_lh(tb.font) as i32;
                for (ri, row) in tb.rows.iter_mut().enumerate() {
                    let Some(&(_, top)) = row_tops.iter().find(|(l, _)| *l == row.line) else { continue };
                    let y = oy + top;
                    let header = tab.lines[row.line].header;
                    // Cobre o realce de seleção da linha crua (1 px) sob a tabela.
                    canvas.clear_rect(ox, y, tw, rh, bg);
                    if ri == 0 {
                        canvas.rect(ox, y, tw, 1, RULE_SOFT);
                    }
                    canvas.rect(ox, y + rh - 1, tw, 1, if header { RULE_STRONG } else { RULE_SOFT });
                    let cursor_cell = (cursor.line == row.line).then(|| cell_index(&tab.lines[row.line].pipes, cursor.index, row.cells.len().max(1)));
                    for (ci, cell) in row.cells.iter_mut().enumerate() {
                        let cw = tb.col_w[ci] as i32;
                        let cx = ox + tb.col_x[ci] as i32;
                        let tx = match tb.align[ci] {
                            2 => cx + cw - hpad - cell.w as i32,
                            1 => cx + (cw - cell.w as i32) / 2,
                            _ => cx + hpad,
                        };
                        let ty = y + vpad;
                        let rect = Rect::new(cx, y, cw, rh);
                        canvas.set_clip(rect.intersect(&editor));
                        if let Some((s, e)) = sel {
                            let l = row.line;
                            if s.line <= l && e.line >= l {
                                let len = cell.end - cell.start;
                                let ls = if s.line < l { 0 } else { s.index.saturating_sub(cell.start).min(len) };
                                let le = if e.line > l { len } else { e.index.saturating_sub(cell.start).min(len) };
                                if le > ls {
                                    for run in cell.buffer.layout_runs() {
                                        for (hx, hw) in run.highlight(Cursor::new(0, ls), Cursor::new(0, le)) {
                                            canvas.rect(tx + hx as i32, ty + run.line_top as i32, hw.max(1.0) as i32, run.line_height as i32, SELECTION);
                                        }
                                    }
                                }
                            }
                        }
                        {
                            let mut r = FastRenderer { canvas, fs: font_system, cache: swash, ox: tx, oy: ty };
                            render_buffer(&cell.buffer, &mut r, WHITE);
                        }
                        if focused && cursor_cell == Some(ci) {
                            let sub = cursor.index.saturating_sub(cell.start).min(cell.end - cell.start);
                            if let Some((px, py)) = cell.buffer.cursor_position(&Cursor::new(0, sub)) {
                                canvas.rect(tx + px as i32, ty + py as i32, cursor_w, cur_lh, WHITE);
                            }
                        }
                        cells.push(CellHit { rect, line: row.line, bi, ri, ci, tx });
                    }
                    canvas.set_clip(editor);
                }
            }
            let in_table = tab.tables.iter().any(|t| cursor.line >= t.start && cursor.line <= t.end);
            let in_column = tab.column_of(cursor.line).is_some();
            // ---- linhas com imagem: faixas texto | imagem | texto ----
            let row_tops: Vec<(usize, i32)> = tab.editor.with_buffer(|b| {
                b.layout_runs().filter(|r| tab.img_rows.iter().any(|row| row.line == r.line_i)).map(|r| (r.line_i, r.line_top as i32)).collect()
            });
            let in_img_row = tab.img_rows.iter().any(|r| r.line == cursor.line);
            let mut sel_shown = false;
            for (ri, row) in tab.img_rows.iter().enumerate() {
                let Some(&(_, top)) = row_tops.iter().find(|(l, _)| *l == row.line) else { continue };
                let y = oy + top;
                canvas.set_clip(editor);
                // Cobre o realce de seleção da linha crua invisível.
                canvas.clear_rect(ox, y, (text_w.max(row.w)) as i32, row.h as i32, bg);
                for &(k, ix, iy) in &row.imgs {
                    let im = &tab.inline_imgs[k];
                    let Some(bm) = images.scaled(&im.path, im.w) else { continue };
                    let rect = Rect::new(ox + ix as i32, y + iy as i32, bm.w as i32, bm.h as i32);
                    canvas.blit(rect.x, rect.y, bm.w, bm.h, &bm.rgba);
                    // Borda fina: branca na selecionada, apagada sob o mouse.
                    let key = Some((im.line, im.start));
                    let border = if is_cur && *img_sel == key {
                        sel_shown = true;
                        Some(WHITE)
                    } else if is_cur && *img_hover == key {
                        Some(DIM2)
                    } else {
                        None
                    };
                    if let Some(c) = border {
                        let t = scale.max(1);
                        canvas.rect(rect.x - t, rect.y - t, rect.w + 2 * t, t, c);
                        canvas.rect(rect.x - t, rect.bottom(), rect.w + 2 * t, t, c);
                        canvas.rect(rect.x - t, rect.y, t, rect.h, c);
                        canvas.rect(rect.right(), rect.y, t, rect.h, c);
                    }
                    img_hits.push(ImgHit { rect, line: im.line, start: im.start, end: im.end });
                }
                for (si, seg) in row.segs.iter().enumerate() {
                    let (tx, ty) = (ox + seg.x as i32, y + seg.y as i32);
                    let len = seg.end - seg.start;
                    if let Some((s, e)) = sel {
                        let l = row.line;
                        if s.line <= l && e.line >= l {
                            let ls = if s.line < l { 0 } else { s.index.saturating_sub(seg.start).min(len) };
                            let le = if e.line > l { len } else { e.index.saturating_sub(seg.start).min(len) };
                            if le > ls {
                                for run in seg.buffer.layout_runs() {
                                    for (hx, hw) in run.highlight(Cursor::new(0, ls), Cursor::new(0, le)) {
                                        canvas.rect(tx + hx as i32, ty + run.line_top as i32, hw.max(1.0) as i32, run.line_height as i32, SELECTION);
                                    }
                                }
                            }
                        }
                    }
                    {
                        let mut r = FastRenderer { canvas, fs: font_system, cache: swash, ox: tx, oy: ty };
                        render_buffer(&seg.buffer, &mut r, WHITE);
                    }
                    if seg.start == 0 {
                        // Marcadores de bloco (lista, tarefa, citação) do começo da linha.
                        let info = [&tab.lines[row.line]];
                        let decos = collect_decos(&seg.buffer, &info, font_px, text_w, scale, &[row.line], &[], &[], (0.0, text_w));
                        draw_decos(canvas, decos, tx, ty, &mut checkboxes, &mut toggles, &mut timers);
                    }
                    let hit_w = (seg.hit_end - seg.x).max(1.0) as i32;
                    seg_hits.push(SegHit { rect: Rect::new(tx, y, hit_w, row.h as i32), line: row.line, start: seg.start, ri, si, tx, ty });
                }
            }
            if is_cur && !sel_shown {
                *img_sel = None;
            }
            // ---- desenhos: posição na tela (desenhados depois, com o texto) ----
            if !tab.draws.is_empty() {
                let tops: Vec<(usize, i32)> = tab.editor.with_buffer(|b| {
                    b.layout_runs().filter(|r| tab.draws.iter().any(|d| d.start == r.line_i)).map(|r| (r.line_i, r.line_top as i32)).collect()
                });
                for (bi, d) in tab.draws.iter().enumerate() {
                    let Some(&(_, top)) = tops.iter().find(|(l, _)| *l == d.start) else { continue };
                    let h = tab.draw_height(d.start, font_px) as i32;
                    let rect = Rect::new(ox, oy + top, text_w as i32, h);
                    if rect.intersect(&editor).h > 0 {
                        draw_places.push((pi, bi, rect));
                    }
                }
            }
            // Prévia da imagem sendo arrastada: 50 % de opacidade e menos saturada,
            // no ponto onde ela cairia.
            if let Some(g) = img_ghost.as_ref().filter(|_| is_cur) {
                if let (Some((x, y, _)), Some(bm)) = (tab.caret_xy(g.target), images.ghost(&g.path, g.w)) {
                    let (x, y) = (ox + x.round() as i32, oy + y.round() as i32);
                    canvas.set_clip(editor);
                    canvas.blit_rgba(x, y, bm.w, bm.h, &bm.rgba);
                    canvas.rect(x - cursor_w, y, cursor_w, bm.h as i32, DIM);
                }
            }
            if focused && !in_column && !in_table && !sel_shown {
                if in_img_row {
                    if let Some((cx, cy, ch)) = tab.caret_xy(cursor) {
                        canvas.set_clip(editor);
                        canvas.rect(ox + cx as i32, oy + cy as i32, cursor_w, ch as i32, WHITE);
                    }
                } else if let Some((cx, cy)) = tab.editor.cursor_position() {
                    let lh = tab.editor.with_buffer(|b| {
                        b.layout_runs().find(|r| r.line_i == tab.editor.cursor().line).map(|r| r.line_height as i32)
                    });
                    let dy = tab.line_shift.get(cursor.line).copied().unwrap_or(0);
                    canvas.rect(ox + cx, oy + cy + dy, cursor_w, lh.unwrap_or(line_height), WHITE);
                }
            }
            // Só a página atual responde a cliques em caixas, imagens etc.
            if is_cur {
                // Linhas que a alça ⠿ pode arrastar (texto comum, toggles, listas…).
                line_rows = tab.editor.with_buffer(|b| {
                    let mut v: Vec<(usize, i32, i32, i32)> = Vec::new();
                    for r in b.layout_runs() {
                        if !tab.draggable(r.line_i) {
                            continue;
                        }
                        let (top, bot) = (oy + r.line_top as i32, oy + (r.line_top + r.line_height) as i32);
                        match v.last_mut() {
                            Some(last) if last.0 == r.line_i => last.2 = bot,
                            _ => v.push((r.line_i, top, bot, r.line_height as i32)),
                        }
                    }
                    v
                });
                line_x = ox;
                cur_vm = tab.vmetrics();
            }
            if !is_cur {
                checkboxes.truncate(marks.0);
                timers.truncate(marks.7);
                toggles.truncate(marks.1);
                cols.truncate(marks.2);
                col_divs.truncate(marks.3);
                cells.truncate(marks.4);
                img_hits.truncate(marks.5);
                seg_hits.truncate(marks.6);
            }
            canvas.set_clip(editor);
            page_rects.push((Rect::new(ox, editor.y, text_w as i32, editor.h), pi));
            // Lixeira da página (a primeira não pode ser apagada): na faixa
            // acima do texto, na página atual ou sob o mouse.
            if pi > 0 && (is_cur || Rect::new(ox, editor.y, text_w as i32, editor.h).contains(hover.0, hover.1)) {
                let b = ((mt as f32) * 0.9).round() as i32;
                page_trash.push((Rect::new(ox + text_w as i32 - b, editor.y + (mt - b) / 2, b, b), pi));
            }
            // Borda direita da página: alça para alargar/estreitar esta página.
            let gx = ox + text_w as i32 + page_gap / 2;
            if npages > 1 && pi + 1 < npages {
                canvas.rect(gx, oy, 1, editor.bottom() - oy - mt, LINE);
            }
            if grip_hot == Some(pi) {
                canvas.rect(gx - 1, oy, 3, editor.bottom() - oy - mt, DIM);
            }
            page_grips.push((Rect::new(gx - COL_GRIP, oy, 2 * COL_GRIP + 1, editor.bottom() - oy), pi));
            canvas.reset_clip();
            }
            prof_add(prof, P_DECOS, pt);
            pt = Instant::now();
        }
        let (draw_hits, draw_btns, draw_panels) = self.paint_draws(canvas, &draw_places, editor);
        // Réguas `___`: de margem a margem da janela, por cima das páginas
        // vizinhas (cujas tabelas e imagens pintam fundo preto).
        canvas.set_clip(editor);
        for (y, t) in full_rules {
            canvas.rect(editor.x + ml, y - t / 2, editor.w - 2 * ml, t, white(0x40));
        }
        canvas.reset_clip();
        let page_add = {
            // "+" depois da última página; se ela passa da janela, preso à borda visível.
            let b = (font_px * 1.5).round() as i32;
            let last_right = ox_base + lefts.last().copied().unwrap_or(0) + widths.last().copied().unwrap_or(0) - hs;
            let bx = (last_right + page_gap).min(editor.right() - ml / 2 - b);
            Rect::new(bx, oy, b, b)
        };
        if page_add.w > 0 && page_add.x < editor.right() {
            let hot = page_add.contains(self.hover.0, self.hover.1);
            canvas.set_clip(editor);
            let last_right = ox_base + lefts.last().copied().unwrap_or(0) + widths.last().copied().unwrap_or(0) - hs;
            if page_add.x < last_right + page_gap {
                // Preso à borda, por cima de uma página: botão com fundo e contorno.
                let m = self.px(3.0);
                canvas.rounded_outline(page_add.x - m, page_add.y - m, page_add.w + 2 * m, page_add.h + 2 * m, self.px(RADIUS_SM) + m, BORDER, BLACK);
            }
            if hot {
                canvas.rounded_rect(page_add.x, page_add.y, page_add.w, page_add.h, self.px(RADIUS_SM), HOVER);
            }
            let (cx, cy, d) = (page_add.x + page_add.w / 2, page_add.y + page_add.h / 2, page_add.w / 4);
            let t = self.px(1.5).max(1);
            let c = if hot { WHITE } else { DIM2 };
            canvas.rect(cx - d, cy - t / 2, 2 * d + 1, t, c);
            canvas.rect(cx - t / 2, cy - d, t, 2 * d + 1, c);
            canvas.reset_clip();
        }

        // ---- alça ⠿ da linha sob o mouse e indicador de onde ela cai ----
        let mut line_grip = None;
        canvas.set_clip(editor);
        let gsz = (font_px * 1.1).round() as i32;
        let grip_line = self.line_drag.as_ref().map(|d| d.a).or(self.line_hover);
        if let Some(&(l, top, _, rh)) = grip_line.and_then(|l| line_rows.iter().find(|r| r.0 == l)) {
            let r = Rect::new(line_x - gsz - self.px(SP1), top + (rh - gsz) / 2, gsz, gsz);
            let hot = r.contains(self.hover.0, self.hover.1) || self.line_drag.is_some();
            if hot {
                canvas.rounded_rect(r.x, r.y, r.w, r.h, self.px(RADIUS_SM), HOVER);
            }
            // Seis pontinhos (2 × 3).
            let d = self.px(2.0).max(2);
            let c = if hot { WHITE } else { DIM };
            for (i, j) in [(0, 0), (1, 0), (0, 1), (1, 1), (0, 2), (1, 2)] {
                let x = r.x + r.w / 2 - d - d / 2 + i * d * 2;
                let y = r.y + r.h / 2 - d / 2 - d * 2 + j * d * 2;
                canvas.rect(x, y, d, d, c);
            }
            line_grip = Some((r, l));
        }
        if let Some((x, y, w)) = self.line_drag.as_ref().and_then(|d| d.bar) {
            canvas.rect(x, y - 1, w, self.px(2.0).max(2), rgb(0x4d, 0xab, 0xf7));
        }

        // ---- lixeira das páginas (clique duas vezes para apagar) ----
        let armed = self.page_trash_armed.filter(|(_, t)| t.elapsed() < PAGE_TRASH_CONFIRM).map(|(p, _)| p);
        for &(r, pi) in &page_trash {
            if armed == Some(pi) {
                canvas.rounded_rect(r.x, r.y, r.w, r.h, self.px(RADIUS_SM), rgb(0xc9, 0x2a, 0x2a));
                let msg = "clique de novo para apagar a página";
                let tw = self.text_w_cached(msg, UI_FONT_SM);
                self.label(canvas, msg, r.x - self.px(SP2) - tw, r.y + r.h / 2, UI_FONT_SM, Weight::SEMIBOLD, rgb(0xff, 0x6b, 0x6b), 0, None);
                self.icon_button(canvas, r, 2);
            } else {
                self.icon_button(canvas, r, 2);
            }
        }

        // ---- barras de rolagem (só quando há o que rolar) ----
        let bar_t = self.px(6.0).max(4);
        let bar_m = self.px(3.0);
        let bar_hot = |r: Rect, h: (i32, i32)| Rect::new(r.x - 4, r.y - 4, r.w + 8, r.h + 8).contains(h.0, h.1);
        let hbar = {
            let view = (editor.w - 2 * ml).max(1) as f32;
            let total = (lefts.last().copied().unwrap_or(0) + widths.last().copied().unwrap_or(0)) as f32;
            (widths.len() > 1 && total > view + 1.0).then(|| {
                let track = Rect::new(editor.x + ml, editor.bottom() - bar_t - bar_m, view as i32, bar_t);
                let tw = ((track.w as f32 * view / total) as i32).max(self.px(32.0)).min(track.w);
                let tx = track.x + ((track.w - tw) as f32 * (hs as f32 / (total - view)).clamp(0.0, 1.0)) as i32;
                ScrollBar { track, thumb: Rect::new(tx, track.y, tw, bar_t), total, view }
            })
        };
        let vbar = {
            let (top, total, view) = cur_vm;
            (total > view + 1.0 && view > 0.0).then(|| {
                let bottom = editor.bottom() - if hbar.is_some() { bar_t + bar_m * 2 } else { bar_m };
                let track = Rect::new(editor.right() - bar_t - bar_m, editor.y + bar_m, bar_t, bottom - editor.y - bar_m);
                let th = ((track.h as f32 * view / total) as i32).max(self.px(32.0)).min(track.h);
                let ty = track.y + ((track.h - th) as f32 * (top / (total - view)).clamp(0.0, 1.0)) as i32;
                ScrollBar { track, thumb: Rect::new(track.x, ty, bar_t, th), total, view }
            })
        };
        for (bar, vertical) in [(hbar, false), (vbar, true)] {
            let Some(b) = bar else { continue };
            let active = self.bar_drag.is_some_and(|d| d.vertical == vertical);
            let hot = active || bar_hot(b.track, self.hover);
            canvas.rounded_rect(b.track.x, b.track.y, b.track.w, b.track.h, bar_t / 2, white(if hot { 0x14 } else { 0x00 }));
            let th = b.thumb;
            canvas.rounded_rect(th.x, th.y, th.w, th.h, bar_t / 2, white(if active { 0x90 } else if hot { 0x66 } else { 0x38 }));
        }
        canvas.reset_clip();

        // ---- rodapé ----
        let fy = h - footer_h;
        self.paint_footer(canvas);

        t(self, "paint: rodapé");
        self.traced = true;
        prof_add(&mut self.prof, P_FOOTER, pt);
        pt = Instant::now();

        // ---- painel de notas ----
        let mut panel = Rect::default();
        let mut rows = Vec::new();
        if self.list_open {
            self.paint_list(canvas, header_h, &mut panel, &mut rows);
        }
        if self.picker.is_some() {
            self.paint_picker(canvas, fy);
        }
        if self.glyphs.is_some() {
            self.paint_glyphs(canvas, header_h);
        }
        if self.slash.is_some() {
            self.paint_slash(canvas, ox, oy, editor);
        }
        if self.ctx.is_some() {
            self.paint_ctx(canvas, editor);
        }
        prof_add(&mut self.prof, P_PANELS, pt);

        self.hits = Hits {
            list_btn,
            new_btn,
            trash_btn,
            close_btn,
            header: Rect::new(0, 0, w, header_h),
            editor,
            text_origin: (ox, oy),
            panel,
            rows,
            tabs,
            tab_closes,
            checkboxes,
            timers,
            toggles,
            cols,
            col_divs,
            cells,
            segs: seg_hits,
            images: img_hits,
            pages: page_rects,
            page_grips,
            page_add,
            draws: draw_hits,
            draw_btns,
            draw_panels,
            line_rows,
            line_grip,
            hbar,
            vbar,
            page_trash,
        };
    }

    /// Rodapé: status (ou a contagem do timer), dica de atalhos e contadores.
    /// Também é tudo o que o tique do timer redesenha (`App::draw`).
    fn paint_footer(&mut self, canvas: &mut Canvas) {
        let (w, h) = (canvas.w, canvas.h);
        let footer_h = self.px(FOOTER_H);
        let fy = h - footer_h;
        canvas.clear_rect(0, fy, w, footer_h, color_of(self.bg()));
        canvas.rect(0, fy, w, 1, LINE);
        let fcy = fy + footer_h / 2;
        let (status, timer, words, chars, page) = {
            let t = self.tab();
            let page = if t.pages.len() > 1 { format!("página {} de {}  ·  ", t.cur + 1, t.pages.len()) } else { String::new() };
            // Timer rodando nesta nota: contagem regressiva no lugar do status.
            let now = agenda::now();
            let timer = t.pages.iter().find_map(|p| {
                p.lines.iter().enumerate().find_map(|(li, info)| match info.timer.as_ref().map(|t| t.state) {
                    Some(agenda::TState::Run(sod)) => Some((agenda::fmt_left(agenda::resolve_clock(sod, now) - now), agenda::title_of_line(&p.line_text(li)))),
                    _ => None,
                })
            });
            (t.status.clone(), timer, t.words, t.chars, page)
        };
        // Os números mudam a cada tecla: só eles são moldados; as palavras ficam no cache.
        let (ws, cs) = (words.to_string(), chars.to_string());
        let parts = [
            (page.as_str(), false),
            (ws.as_str(), true),
            (if words == 1 { " palavra  ·  " } else { " palavras  ·  " }, false),
            (cs.as_str(), true),
            (if chars == 1 { " caractere" } else { " caracteres" }, false),
        ];
        let cw = self.label_row(canvas, &parts, w - self.px(SP4), fcy, DIM2);
        let x0 = self.px(SP4);
        let sw = match timer {
            // Em três pedaços: o `⏱` (emoji, molde caro) e o título ficam no
            // cache; só os algarismos, que mudam a cada segundo, são moldados.
            Some((left, title)) => {
                let mut x = x0;
                x += self.label(canvas, agenda::TIMER, x, fcy, UI_FONT_SM, Weight::NORMAL, DIM, 0, None);
                // Largura fixa (a de "0:00" com o mesmo número de algarismos),
                // para o resto do rodapé não tremer a cada segundo.
                let slot = self.text_w_cached(&format!(" {}", left.replace(|c: char| c.is_ascii_digit(), "0")), UI_FONT_SM) + self.px(2.0);
                x += self.label_once(canvas, &format!(" {left}"), x, fcy, UI_FONT_SM, DIM).max(slot);
                let rest = ((w / 3) - (x - x0)).max(0) as f32;
                x += self.label(canvas, &format!(" · {title}"), x, fcy, UI_FONT_SM, Weight::NORMAL, DIM, 0, Some(rest));
                x - x0
            }
            None => self.label(canvas, &status, x0, fcy, UI_FONT_SM, Weight::NORMAL, DIM, 0, Some((w / 3) as f32)),
        };
        let hint = "Ctrl+L notas · Ctrl+N nova · Ctrl+. emoji · Ctrl+, símbolos · Shift+Enter quebra curta · Esc sair";
        let hx = x0 + sw + self.px(SP6);
        let hint_max = (w - self.px(SP4) - cw - self.px(SP6) - hx).max(0) as f32;
        if hint_max > self.px(60.0) as f32 {
            self.label(canvas, hint, hx, fcy, UI_FONT_SM, Weight::NORMAL, DIM2, 0, Some(hint_max));
        }
    }

    /// Largura de um rótulo (moldado uma vez e guardado no cache de rótulos).
    fn text_w_cached(&mut self, text: &str, size: f32) -> i32 {
        let key = LabelKey { text: text.to_string(), size: size.to_bits(), weight: Weight::NORMAL.0, max_w: None, scale: self.scale };
        if let Some((_, b)) = self.labels.iter().find(|(k, _)| *k == key) {
            return Self::text_width(b).ceil() as i32;
        }
        let b = self.make_text(text, size, Weight::NORMAL, None);
        let w = Self::text_width(&b).ceil() as i32;
        if self.labels.len() >= LABEL_CACHE {
            self.labels.remove(0);
        }
        self.labels.push((key, b));
        w
    }

    /// Desenhos visíveis (formas, textos) e, no que está em edição, seleção,
    /// barra de ferramentas e painel de propriedades. Devolve as áreas
    /// clicáveis da página atual.
    #[allow(clippy::type_complexity)]
    fn paint_draws(&mut self, canvas: &mut Canvas, places: &[(usize, usize, Rect)], editor: Rect) -> (Vec<(Rect, usize, f32)>, Vec<(Rect, DrawBtn)>, Vec<Rect>) {
        let mut hits = Vec::new();
        let mut btns = Vec::new();
        let mut panels = Vec::new();
        let k = draw_unit(self.font_px());
        let active = self.active;
        let cur_page = self.tab().cur;
        for &(pi, bi, rect) in places {
            let start = self.tabs[active].pages[pi].draws[bi].start;
            let editing = self.draw_ed.as_ref().is_some_and(|d| d.tab == active && d.page == pi && d.ed.line == start);
            let doc = match &self.draw_ed {
                Some(d) if editing => d.ed.doc.clone(),
                _ => self.tabs[active].pages[pi].draws[bi].doc.clone(),
            };
            let clip = rect.intersect(&editor);
            canvas.set_clip(clip);
            let hovered = rect.contains(self.hover.0, self.hover.1);
            if editing {
                canvas.rect(rect.x, rect.y, rect.w, rect.h, white(0x08));
                canvas.stroke_rect(rect.x - 1, rect.y - 1, rect.w + 2, rect.h + 2, 1, white(0x30));
            } else if hovered && pi == cur_page {
                canvas.stroke_rect(rect.x - 1, rect.y - 1, rect.w + 2, rect.h + 2, 1, white(0x18));
            }
            if doc.els.is_empty() && !editing {
                canvas.stroke_rect(rect.x, rect.y, rect.w, rect.h, 1, white(0x20));
                self.label(canvas, "Desenho vazio: clique para desenhar", rect.x + rect.w / 2, rect.y + rect.h / 2, UI_FONT, Weight::NORMAL, DIM2, 1, None);
            }
            let typing = if editing { self.draw_ed.as_ref().and_then(|d| d.ed.typing) } else { None };
            let mut texts = Vec::new();
            draw::render(&doc, canvas, rect.x as f32, rect.y as f32, k, &mut texts, None);
            let mut caret = None;
            let (cpos, tsel) = self.draw_ed.as_ref().map_or((0, None), |d| (d.ed.caret, d.ed.text_sel()));
            for t in &texts {
                let mark = (Some(t.id) == typing).then_some((cpos, tsel));
                let at = self.draw_text(canvas, t, mark);
                if mark.is_some() {
                    caret = Some(at);
                }
            }
            if editing {
                // Texto novo ainda vazio: só o cursor.
                if let Some(id) = typing {
                    if let (None, Some(e)) = (caret, doc.get(id)) {
                        let lh = e.st.font * k * 1.25;
                        let (x, y) = if e.kind == draw::Kind::Text {
                            (rect.x as f32 + e.x * k, rect.y as f32 + e.y * k)
                        } else {
                            let (x0, y0, x1, y1) = e.bounds();
                            (rect.x as f32 + (x0 + x1) / 2.0 * k, rect.y as f32 + (y0 + y1) / 2.0 * k - lh / 2.0)
                        };
                        caret = Some((x as i32, y as i32, lh as i32));
                    }
                    if let Some((x, y, h)) = caret {
                        canvas.rect(x + 1, y, self.px(2.0).max(1), h, WHITE);
                    }
                }
                self.paint_draw_ui(canvas, rect, editor, k, &doc, &mut btns, &mut panels);
            }
            canvas.reset_clip();
            if pi == cur_page {
                hits.push((rect, start, k));
            }
        }
        (hits, btns, panels)
    }

    /// Texto de um desenho. Com `mark` (cursor e seleção, em bytes, do texto
    /// em digitação) pinta a seleção por baixo e devolve onde fica o cursor
    /// (x, topo, altura da linha); sem ele, onde fica o fim do texto.
    fn draw_text(&mut self, canvas: &mut Canvas, t: &draw::TextItem, mark: Option<(usize, Option<(usize, usize)>)>) -> (i32, i32, i32) {
        let lh = (t.size * 1.25).round();
        // Moldar é o caro: os textos ficam num cache (redesenhar a nota com um
        // desenho na tela não molda tudo de novo a cada tecla).
        let key = cache_key((&t.text, t.size.to_bits(), t.color, t.alpha, t.center));
        let idx = match self.draw_texts.iter().position(|(k, _, _)| *k == key) {
            Some(i) => i,
            None => {
                let mut b = Buffer::new(&mut self.font_system, Metrics::new(t.size.max(1.0), lh.max(1.0)));
                b.set_wrap(Wrap::None);
                b.set_size(None, None);
                let attrs = Attrs::new().family(Family::SansSerif).color(rgba((t.color >> 16) as u8, (t.color >> 8) as u8, t.color as u8, t.alpha));
                // Rótulos centralizados linha a linha.
                b.set_text(&t.text, &attrs, Shaping::Advanced, t.center.then_some(cosmic_text::Align::Center));
                b.shape_until_scroll(&mut self.font_system, false);
                let w = Self::text_width(&b);
                if t.center {
                    b.set_size(Some(w.ceil() + 1.0), None);
                    b.shape_until_scroll(&mut self.font_system, false);
                }
                if self.draw_texts.len() >= 96 {
                    self.draw_texts.remove(0);
                }
                self.draw_texts.push((key, b, w));
                self.draw_texts.len() - 1
            }
        };
        let (_, b, w) = &self.draw_texts[idx];
        let w = *w;
        let nlines = b.layout_runs().count().max(1) as f32;
        let (x, y) = if t.center { (t.x - w / 2.0, t.y - nlines * lh / 2.0) } else { (t.x, t.y) };
        let mut end = b.layout_runs().last().map(|r| {
            let rx = if t.center { (w - r.line_w) / 2.0 } else { 0.0 };
            ((x + rx + r.line_w) as i32, (y + r.line_top) as i32, lh as i32)
        });
        if let Some((caret, sel)) = mark {
            // Byte → (linha, índice na linha): uma linha de layout por `\n`.
            let pos = |i: usize| {
                let i = i.min(t.text.len());
                let line = t.text[..i].matches('\n').count();
                let start = t.text[..i].rfind('\n').map_or(0, |p| p + 1);
                Cursor::new(line, i - start)
            };
            let x_at = |r: &cosmic_text::LayoutRun, c: Cursor| -> f32 {
                if c.index == 0 { 0.0 } else { r.highlight(Cursor::new(c.line, 0), c).last().map_or(0.0, |(hx, hw)| hx + hw) }
            };
            let c = pos(caret);
            for r in b.layout_runs() {
                let rx = if t.center { (w - r.line_w) / 2.0 } else { 0.0 };
                if let Some((sa, sb)) = sel {
                    let (a, z) = (pos(sa), pos(sb));
                    if r.line_i >= a.line && r.line_i <= z.line {
                        let x0 = if r.line_i == a.line { x_at(&r, a) } else { 0.0 };
                        let x1 = if r.line_i == z.line { x_at(&r, z) } else { r.line_w + lh * 0.25 };
                        canvas.rect((x + rx + x0) as i32, (y + r.line_top) as i32, (x1 - x0).max(1.0) as i32, lh as i32, SELECTION);
                    }
                }
                if r.line_i == c.line {
                    end = Some(((x + rx + x_at(&r, c)) as i32, (y + r.line_top) as i32, lh as i32));
                }
            }
        }
        let Ui { font_system, swash, draw_texts, .. } = self;
        let mut r = FastRenderer { canvas, fs: font_system, cache: swash, ox: x.round() as i32, oy: y.round() as i32 };
        render_buffer(&draw_texts[idx].1, &mut r, WHITE);
        end.unwrap_or((x as i32, y as i32, lh as i32))
    }

    /// Seleção, barra de ferramentas e painel de propriedades do desenho em edição.
    #[allow(clippy::too_many_arguments)]
    fn paint_draw_ui(&mut self, canvas: &mut Canvas, rect: Rect, editor: Rect, k: f32, doc: &draw::Doc, btns: &mut Vec<(Rect, DrawBtn)>, panels: &mut Vec<Rect>) {
        let Some(de) = self.draw_ed.as_ref() else { return };
        let (sel, tool, lock, marquee, style, kinds, typing) = (de.ed.sel.clone(), de.ed.tool, de.ed.lock, de.ed.marquee(), de.ed.shown_style(), de.ed.shown_kinds(), de.ed.typing);
        let accent = rgba((DRAW_ACCENT >> 16) as u8, (DRAW_ACCENT >> 8) as u8, DRAW_ACCENT as u8, 255);
        let to = |p: (f32, f32)| (rect.x + (p.0 * k).round() as i32, rect.y + (p.1 * k).round() as i32);
        // Seleção: caixa de cada elemento; alças no único selecionado.
        for id in &sel {
            let Some(e) = doc.get(*id) else { continue };
            let (x0, y0, x1, y1) = e.bounds();
            let m = 4.0;
            let (a, b) = (to((x0 - m, y0 - m)), to((x1 + m, y1 + m)));
            canvas.stroke_rect(a.0, a.1, (b.0 - a.0).max(2), (b.1 - a.1).max(2), 1, accent);
        }
        if let [id] = sel[..] {
            if let Some(e) = doc.get(id) {
                let hs = self.px(8.0);
                for (_, q) in draw::handles(e) {
                    let c = to(q);
                    canvas.rounded_rect(c.0 - hs / 2, c.1 - hs / 2, hs, hs, if e.kind.is_path() { hs / 2 } else { 2 }, accent);
                    canvas.rounded_rect(c.0 - hs / 2 + 1, c.1 - hs / 2 + 1, hs - 2, hs - 2, if e.kind.is_path() { hs / 2 } else { 2 }, BLACK);
                }
            }
        }
        if let Some((a, b)) = marquee {
            let (a, b) = (to(a), to(b));
            let r = Rect::new(a.0.min(b.0), a.1.min(b.1), (a.0 - b.0).abs(), (a.1 - b.1).abs());
            canvas.rect(r.x, r.y, r.w, r.h, rgba(0x8f, 0x8c, 0xf0, 0x22));
            canvas.stroke_rect(r.x, r.y, r.w.max(2), r.h.max(2), 1, accent);
        }
        // Alça da altura (borda de baixo).
        let gw = self.px(36.0);
        canvas.rounded_rect(rect.x + rect.w / 2 - gw / 2, rect.bottom() - self.px(3.0), gw, self.px(4.0), self.px(2.0), white(0x50));

        canvas.set_clip(editor);
        // ---- barra de ferramentas (no alto do desenho, centralizada) ----
        let b = self.px(30.0);
        let gap = self.px(2.0);
        let pad = self.px(4.0);
        let done_w = self.text_w_cached("Concluir", UI_FONT_SM) + self.px(SP4);
        let n = draw::Tool::BAR.len() as i32 + 2;
        let bar_w = n * (b + gap) + done_w + 2 * pad + self.px(SP2);
        let bar = Rect::new((rect.x + (rect.w - bar_w) / 2).max(editor.x), rect.y + self.px(SP2), bar_w, b + 2 * pad);
        canvas.rounded_outline(bar.x, bar.y, bar.w, bar.h, self.px(RADIUS), BORDER, BLACK);
        panels.push(bar);
        let mut x = bar.x + pad;
        for (t, name, letter, digit) in draw::Tool::BAR {
            let r = Rect::new(x, bar.y + pad, b, b);
            let on = t == tool;
            let hot = r.contains(self.hover.0, self.hover.1);
            if on {
                canvas.rounded_rect(r.x, r.y, r.w, r.h, self.px(RADIUS_SM), rgba(0x8f, 0x8c, 0xf0, 0x55));
            } else if hot {
                canvas.rounded_rect(r.x, r.y, r.w, r.h, self.px(RADIUS_SM), HOVER);
            }
            draw::icon(canvas, t, r, if on { 0xffffff } else { 0xcfcfcf });
            if hot {
                let tip = format!("{name} · {} ou {}", letter.to_ascii_uppercase(), digit);
                let tw = self.text_w_cached(&tip, UI_FONT_XS) + self.px(SP3);
                let tr = Rect::new(r.x + r.w / 2 - tw / 2, bar.bottom() + self.px(4.0), tw, self.px(20.0));
                canvas.rounded_outline(tr.x, tr.y, tr.w, tr.h, self.px(RADIUS_SM), BORDER, BLACK);
                self.label(canvas, &tip, tr.x + tr.w / 2, tr.y + tr.h / 2, UI_FONT_XS, Weight::NORMAL, WHITE, 1, None);
            }
            btns.push((r, DrawBtn::Tool(t)));
            x += b + gap;
        }
        // Cadeado (Q): ferramenta continua ativa.
        let r = Rect::new(x, bar.y + pad, b, b);
        if lock {
            canvas.rounded_rect(r.x, r.y, r.w, r.h, self.px(RADIUS_SM), rgba(0x8f, 0x8c, 0xf0, 0x55));
        } else if r.contains(self.hover.0, self.hover.1) {
            canvas.rounded_rect(r.x, r.y, r.w, r.h, self.px(RADIUS_SM), HOVER);
        }
        draw::icon(canvas, draw::Tool::Lock, r, if lock { 0xffffff } else { 0xcfcfcf });
        btns.push((r, DrawBtn::Lock));
        x += b + gap;
        // Lixeira: apaga o desenho inteiro.
        let r = Rect::new(x, bar.y + pad, b, b);
        if r.contains(self.hover.0, self.hover.1) {
            canvas.rounded_rect(r.x, r.y, r.w, r.h, self.px(RADIUS_SM), HOVER);
        }
        self.icon_button(canvas, r, 2);
        btns.push((r, DrawBtn::DeleteBlock));
        x += b + gap + self.px(SP2);
        let r = Rect::new(x, bar.y + pad, done_w, b);
        canvas.rounded_rect(r.x, r.y, r.w, r.h, self.px(RADIUS_SM), if r.contains(self.hover.0, self.hover.1) { white(0x30) } else { white(0x1c) });
        self.label(canvas, "Concluir", r.x + r.w / 2, r.y + r.h / 2, UI_FONT_SM, Weight::SEMIBOLD, WHITE, 1, None);
        btns.push((r, DrawBtn::Done));

        // ---- painel de propriedades (à esquerda, abaixo da barra) ----
        // Só com algo selecionado (a forma recém-desenhada fica selecionada):
        // com uma ferramenta ativa o desenho fica livre para desenhar.
        let show = !sel.is_empty() || typing.is_some();
        if !show {
            return;
        }
        let any = |f: &dyn Fn(draw::Kind) -> bool| kinds.iter().any(|k| f(*k));
        let has_box = any(&|k| k.is_box());
        let has_path = any(&|k| matches!(k, draw::Kind::Line | draw::Kind::Arrow));
        let has_stroke = any(&|k| k != draw::Kind::Text);
        let has_text = any(&|k| k == draw::Kind::Text) || sel.iter().any(|id| doc.get(*id).is_some_and(|e| !e.text.is_empty())) || typing.is_some();
        let sw = self.px(20.0);
        let sg = self.px(3.0);
        let cols = 9;
        // Nome da propriedade à esquerda, botões à direita (painel baixo).
        let lab_w = self.px(74.0);
        let pw = lab_w + cols * (sw + sg) - sg + 2 * self.px(SP3);
        // Do lado oposto ao da seleção, para não cobri-la.
        let sel_cx = sel.iter().filter_map(|id| doc.get(*id)).map(|e| { let (x0, _, x1, _) = e.bounds(); (x0 + x1) / 2.0 }).fold(f32::MAX, f32::min);
        let left_half = sel_cx != f32::MAX && rect.x as f32 + sel_cx * k < (rect.x + rect.w / 2) as f32;
        let px0 = if left_half { rect.right() - pw - self.px(SP2) } else { rect.x + self.px(SP2) }.max(editor.x);
        let mut y = bar.bottom() + self.px(SP2);
        let py0 = y;
        // Altura primeiro (fundo do painel), conteúdo depois.
        let mut rows: Vec<(&str, Vec<DrawBtn>)> = Vec::new();
        rows.push(("Traço", draw::COLORS.iter().map(|c| DrawBtn::Stroke(*c)).collect()));
        if has_box {
            let mut v = vec![DrawBtn::Bg(None)];
            v.extend(draw::COLORS.iter().map(|c| DrawBtn::Bg(Some(*c))));
            rows.push(("Fundo", v));
            if style.bg.is_some() {
                rows.push(("Padrão", vec![DrawBtn::Fill(draw::Fill::Hachure), DrawBtn::Fill(draw::Fill::Cross), DrawBtn::Fill(draw::Fill::Solid)]));
            }
        }
        if has_stroke {
            rows.push(("Espessura", draw::WIDTHS.iter().map(|w| DrawBtn::Width(*w)).collect()));
            rows.push(("Traçado", vec![DrawBtn::Dash(draw::Dash::Solid), DrawBtn::Dash(draw::Dash::Dashed), DrawBtn::Dash(draw::Dash::Dotted)]));
        }
        if has_box || has_path {
            rows.push((if has_path && !has_box { "Linha" } else { "Cantos" }, vec![DrawBtn::Round(false), DrawBtn::Round(true)]));
        }
        if has_path {
            rows.push(("Início", draw::Head::ALL.iter().map(|h| DrawBtn::Start(*h)).collect()));
            rows.push(("Fim", draw::Head::ALL.iter().map(|h| DrawBtn::End(*h)).collect()));
        }
        if has_text {
            rows.push(("Texto", draw::FONTS.iter().map(|f| DrawBtn::Font(*f)).collect()));
        }
        rows.push(("Opacidade", draw::OPACITIES.iter().map(|o| DrawBtn::Opacity(*o)).collect()));
        if !sel.is_empty() {
            rows.push(("Ações", vec![DrawBtn::Dup, DrawBtn::Front, DrawBtn::Back, DrawBtn::Del]));
        }
        let row_h = sw + self.px(6.0);
        let ph = rows.len() as i32 * row_h + self.px(SP3);
        let panel = Rect::new(px0, py0, pw, ph);
        canvas.rounded_outline(panel.x, panel.y, panel.w, panel.h, self.px(RADIUS), BORDER, BLACK);
        panels.push(panel);
        y += self.px(SP2);
        for (title, items) in rows {
            self.label(canvas, title, panel.x + self.px(SP3), y + sw / 2, UI_FONT_XS, Weight::NORMAL, DIM, 0, Some(lab_w as f32));
            let mut bx = panel.x + self.px(SP3) + lab_w;
            let by = y;
            for it in items {
                // Botões de texto (tamanho, opacidade, ações) são mais largos.
                let text = match it {
                    DrawBtn::Font(f) => Some(match f as i32 { 16 => "P", 20 => "M", 28 => "G", _ => "GG" }.to_string()),
                    DrawBtn::Opacity(o) => Some(format!("{o}%")),
                    DrawBtn::Dup => Some("Duplicar".to_string()),
                    DrawBtn::Front => Some("Frente".to_string()),
                    DrawBtn::Back => Some("Trás".to_string()),
                    DrawBtn::Del => Some("Apagar".to_string()),
                    _ => None,
                };
                let bw = match &text {
                    Some(t) if t.chars().count() > 3 => (pw - lab_w - 2 * self.px(SP3) - 3 * sg) / 4,
                    Some(_) => sw * 2,
                    None => match it {
                        DrawBtn::Width(_) | DrawBtn::Dash(_) | DrawBtn::Round(_) | DrawBtn::Fill(_) => sw * 2,
                        DrawBtn::Start(_) | DrawBtn::End(_) => (sw * 3) / 2,
                        _ => sw,
                    },
                };
                let r = Rect::new(bx, by, bw, sw);
                let on = match it {
                    DrawBtn::Stroke(c) => style.stroke == c,
                    DrawBtn::Bg(c) => style.bg == c,
                    DrawBtn::Fill(f) => style.fill == f,
                    DrawBtn::Width(w) => style.width == w,
                    DrawBtn::Dash(d) => style.dash == d,
                    DrawBtn::Round(v) => style.round == v,
                    DrawBtn::Start(h) => style.start == h,
                    DrawBtn::End(h) => style.end == h,
                    DrawBtn::Font(f) => style.font == f,
                    DrawBtn::Opacity(o) => style.opacity == o,
                    _ => false,
                };
                let hot = r.contains(self.hover.0, self.hover.1);
                canvas.rounded_rect(r.x, r.y, r.w, r.h, self.px(RADIUS_SM), if on { rgba(0x8f, 0x8c, 0xf0, 0x55) } else if hot { white(0x22) } else { white(0x0e) });
                let inner = Rect::new(r.x + 3, r.y + 3, r.w - 6, r.h - 6);
                match it {
                    DrawBtn::Stroke(c) => canvas.rounded_rect(inner.x, inner.y, inner.w, inner.h, 3, rgba((c >> 16) as u8, (c >> 8) as u8, c as u8, 255)),
                    DrawBtn::Bg(Some(c)) => canvas.rounded_rect(inner.x, inner.y, inner.w, inner.h, 3, rgba((c >> 16) as u8, (c >> 8) as u8, c as u8, 0x90)),
                    DrawBtn::Bg(None) => {
                        canvas.stroke_rect(inner.x, inner.y, inner.w, inner.h, 1, white(0x60));
                        canvas.line(inner.x + 2, inner.bottom() - 3, inner.right() - 3, inner.y + 2, 1, white(0x90));
                    }
                    DrawBtn::Fill(f) => {
                        let st = draw::Style { bg: Some(0xcfcfcf), fill: f, width: 1.0, ..style };
                        draw::sample(canvas, r, 0xcfcfcf, &st, draw::Kind::Rect);
                    }
                    DrawBtn::Width(w) => draw::sample(canvas, r, 0xe0e0e0, &draw::Style { width: w, dash: draw::Dash::Solid, opacity: 100, start: draw::Head::None, end: draw::Head::None, ..style }, draw::Kind::Line),
                    DrawBtn::Dash(d) => draw::sample(canvas, r, 0xe0e0e0, &draw::Style { dash: d, width: 2.0, opacity: 100, start: draw::Head::None, end: draw::Head::None, ..style }, draw::Kind::Line),
                    DrawBtn::Round(v) => {
                        let st = draw::Style { round: v, bg: None, width: 1.5, dash: draw::Dash::Solid, opacity: 100, ..style };
                        if has_box {
                            draw::sample(canvas, r, 0xe0e0e0, &st, draw::Kind::Rect);
                        } else {
                            // Linha reta ou curva: amostra com três pontos.
                            let (x0, y0, w0, h0) = (r.x + 5, r.y + 4, r.w - 10, r.h - 8);
                            if v {
                                for i in 0..w0 {
                                    let t = i as f32 / w0 as f32;
                                    let yy = y0 as f32 + h0 as f32 * (0.5 - 0.5 * (t * std::f32::consts::PI).sin());
                                    canvas.rect(x0 + i, yy as i32 + h0 / 2, 2, 2, white(0xe0));
                                }
                            } else {
                                canvas.line(x0, y0 + h0, x0 + w0 / 2, y0, 2, white(0xe0));
                                canvas.line(x0 + w0 / 2, y0, x0 + w0, y0 + h0, 2, white(0xe0));
                            }
                        }
                    }
                    DrawBtn::Start(h) | DrawBtn::End(h) => {
                        let start = matches!(it, DrawBtn::Start(_));
                        let st = draw::Style { start: if start { h } else { draw::Head::None }, end: if start { draw::Head::None } else { h }, width: 1.5, dash: draw::Dash::Solid, opacity: 100, round: false, ..style };
                        draw::sample(canvas, r, 0xe0e0e0, &st, draw::Kind::Arrow);
                    }
                    _ => {
                        if let Some(t) = &text {
                            self.label(canvas, t, r.x + r.w / 2, r.y + r.h / 2, UI_FONT_XS, Weight::NORMAL, WHITE, 1, None);
                        }
                    }
                }
                btns.push((r, it));
                bx += bw + sg;
            }
            y += row_h;
        }
    }

    /// Solta o que não está na tela: imagens de outras abas (refeitas do
    /// disco se voltarem), o layout de texto das abas escondidas e, com
    /// `glyphs`, as imagens de glifos rasterizados (emoji colorido ocupa
    /// muito). Depois devolve ao sistema a memória livre do processo.
    fn trim_memory(&mut self, glyphs: bool) {
        let active = self.active;
        let keep: HashSet<&str> = self.tabs[active].pages.iter().flat_map(|p| p.lines.iter()).flat_map(|l| l.images.iter()).map(|im| im.path.as_str()).collect();
        self.images.retain(&keep);
        for (ti, tab) in self.tabs.iter_mut().enumerate() {
            if ti == active {
                continue;
            }
            for page in &mut tab.pages {
                page.editor.with_buffer_mut(|b| {
                    for l in &mut b.lines {
                        l.reset_shaping();
                    }
                    b.set_redraw(true);
                });
            }
        }
        self.draw_texts.clear();
        if glyphs {
            self.swash = SwashCache::new();
            release_font_pages();
        }
        // SAFETY: só devolve ao sistema páginas livres do alocador (glibc).
        unsafe {
            libc::malloc_trim(0);
        }
    }

    /// Rótulo em pedaços alinhado à direita em `right`: `(texto, volátil)`;
    /// os voláteis (números) são moldados na hora, os outros vêm do cache.
    fn label_row(&mut self, canvas: &mut Canvas, parts: &[(&str, bool)], right: i32, cy: i32, color: Color) -> i32 {
        let mut widths = Vec::with_capacity(parts.len());
        let mut bufs = Vec::new();
        for &(t, volatile) in parts {
            if t.is_empty() {
                widths.push(0);
            } else if volatile {
                let b = self.make_text(t, UI_FONT_SM, Weight::NORMAL, None);
                widths.push(Self::text_width(&b).ceil() as i32);
                bufs.push(b);
            } else {
                widths.push(self.text_w_cached(t, UI_FONT_SM));
            }
        }
        let total: i32 = widths.iter().sum();
        let lh = (UI_FONT_SM * self.scale as f32 * UI_LEADING).round() as i32;
        let mut x = right - total;
        let mut bufs = bufs.into_iter();
        for (&(t, volatile), w) in parts.iter().zip(widths) {
            if t.is_empty() {
                continue;
            }
            if volatile {
                let b = bufs.next().expect("um buffer por pedaço volátil");
                let Ui { font_system, swash, .. } = self;
                let mut r = FastRenderer { canvas, fs: font_system, cache: swash, ox: x, oy: cy - lh / 2 };
                render_buffer(&b, &mut r, color);
            } else {
                self.label(canvas, t, x, cy, UI_FONT_SM, Weight::NORMAL, color, 0, None);
            }
            x += w;
        }
        total
    }

    /// Rótulo que muda a todo instante (contagem): moldado e desenhado sem
    /// entrar no cache, para não expulsar os rótulos que se repetem.
    fn label_once(&mut self, canvas: &mut Canvas, text: &str, x: i32, cy: i32, size: f32, color: Color) -> i32 {
        let b = self.make_text(text, size, Weight::NORMAL, None);
        let lh = (size * self.scale as f32 * UI_LEADING).round() as i32;
        let w = Self::text_width(&b).ceil() as i32;
        let Ui { font_system, swash, .. } = self;
        let mut r = FastRenderer { canvas, fs: font_system, cache: swash, ox: x, oy: cy - lh / 2 };
        render_buffer(&b, &mut r, color);
        w
    }

    fn paint_tabs(&mut self, canvas: &mut Canvas, x0: i32, x1: i32, header_h: i32) -> (Vec<(Rect, usize)>, Vec<(Rect, usize)>) {
        let n = self.tabs.len().max(1) as i32;
        let gap = self.px(SP1);
        let avail = (x1 - x0).max(self.px(40.0));
        let tab_w = ((avail + gap) / n).clamp(self.px(TAB_MIN_W), self.px(TAB_MAX_W));
        let th = self.px(TAB_H);
        let ty = (header_h - th) / 2;
        let mut tabs = Vec::new();
        let mut closes = Vec::new();
        for i in 0..self.tabs.len() {
            let r = Rect::new(x0 + i as i32 * tab_w, ty, tab_w - gap, th);
            if r.right() > x1 + gap {
                break;
            }
            let active = i == self.active;
            let hovered = r.contains(self.hover.0, self.hover.1);
            if active {
                canvas.rounded_rect(r.x, r.y, r.w, r.h, self.px(RADIUS), TAB_ACTIVE);
            } else if hovered {
                canvas.rounded_rect(r.x, r.y, r.w, r.h, self.px(RADIUS), HOVER);
            }
            let show_close = (active || hovered) && r.w >= self.px(72.0);
            let title = self.tabs[i].title.clone();
            let pad = self.px(TAB_PAD);
            let max_w = (r.w - pad * 2 - if show_close { self.px(TAB_CLOSE) } else { 0 }).max(self.px(10.0)) as f32;
            let color = if active { WHITE } else { DIM };
            let weight = if active { Weight::SEMIBOLD } else { Weight::NORMAL };
            self.label(canvas, &title, r.x + pad, r.y + r.h / 2, UI_FONT, weight, color, 0, Some(max_w));
            if show_close {
                let cs = self.px(TAB_CLOSE);
                let cr = Rect::new(r.right() - cs - self.px(SP1), r.y + (r.h - cs) / 2, cs, cs);
                let ch = cr.contains(self.hover.0, self.hover.1);
                if ch {
                    canvas.rounded_rect(cr.x, cr.y, cr.w, cr.h, self.px(RADIUS_SM), HOVER);
                }
                let d = self.px(4.0);
                let (cx, cy) = (cr.x + cr.w / 2, cr.y + cr.h / 2);
                let c = if ch { WHITE } else { DIM };
                let t = self.px(1.5).max(1);
                canvas.line(cx - d, cy - d, cx + d, cy + d, t, c);
                canvas.line(cx + d, cy - d, cx - d, cy + d, t, c);
                closes.push((cr, i));
            }
            tabs.push((r, i));
        }
        (tabs, closes)
    }

    /// Itens do menu `/` que casam com o que foi digitado depois da barra.
    fn slash_matches(&self) -> Vec<usize> {
        let Some(sl) = &self.slash else { return Vec::new() };
        let tab = self.tab();
        let text = tab.line_text(sl.line);
        let cur = tab.editor.cursor().index.min(text.len());
        let q = text.get(sl.start + 1..cur).unwrap_or("").to_lowercase();
        SLASH_ITEMS
            .iter()
            .enumerate()
            .filter(|(_, (label, key, words))| q.is_empty() || label.to_lowercase().contains(&q) || key.contains(&q) || words.contains(&q))
            .map(|(i, _)| i)
            .collect()
    }

    /// Itens do menu do botão direito que casam com a busca (sem acento).
    fn ctx_matches(&self) -> Vec<usize> {
        let Some(c) = &self.ctx else { return Vec::new() };
        let words: Vec<String> = fold(&c.query).split_whitespace().map(str::to_string).collect();
        (0..CTX_ITEMS.len())
            .filter(|&i| {
                let (label, _, _, kw, needs_sel) = CTX_ITEMS[i];
                if needs_sel && !c.has_sel {
                    return false;
                }
                let hay = fold(&format!("{label} {kw}"));
                words.iter().all(|w| hay.contains(w.as_str()))
            })
            .collect()
    }

    fn paint_ctx(&mut self, canvas: &mut Canvas, area: Rect) {
        let matches = self.ctx_matches();
        let row_h = self.px(MENU_ROW_H);
        let pad = self.px(SP2);
        let pw = self.px(MENU_W + 32.0);
        let search_h = row_h + pad;
        let max_rows = ((area.h - search_h - 3 * pad) / row_h).clamp(1, 12) as usize;
        let shown = matches.len().clamp(1, max_rows);
        let ph = pad * 2 + search_h + row_h * shown as i32;
        let Some(c) = self.ctx.as_mut() else { return };
        c.sel = c.sel.min(matches.len().saturating_sub(1));
        if c.sel < c.top {
            c.top = c.sel;
        } else if c.sel >= c.top + max_rows {
            c.top = c.sel + 1 - max_rows;
        }
        c.top = c.top.min(matches.len().saturating_sub(shown));
        let (sel, top) = (c.sel, c.top);
        let x0 = c.x.min(area.right() - pw - pad).max(area.x + pad);
        let y0 = if c.y + ph > area.bottom() { (c.y - ph).max(area.y) } else { c.y };
        let query = c.query.clone();
        for i in 1..=3 {
            let o = self.px(2.0) * i;
            canvas.rounded_rect(x0 - o / 2, y0 + o / 2, pw + o, ph + o, self.px(RADIUS_LG) + o / 2, white(6));
        }
        canvas.rounded_outline(x0, y0, pw, ph, self.px(RADIUS_LG), BORDER, BLACK);
        // Campo de busca.
        let sx = x0 + pad + self.px(SP3);
        let sy = y0 + pad + row_h / 2;
        let qw = if query.is_empty() {
            self.label(canvas, "Buscar ação…", sx + self.px(SP1), sy, UI_FONT, Weight::NORMAL, DIM2, 0, Some((pw - 2 * pad) as f32));
            -self.px(2.0)
        } else {
            self.label(canvas, &query, sx, sy, UI_FONT, Weight::NORMAL, WHITE, 0, Some((pw - 2 * pad - self.px(SP4)) as f32))
        };
        let caret_h = self.px(16.0);
        canvas.rect(sx + qw + 1, sy - caret_h / 2, self.px(1.5).max(1), caret_h, WHITE);
        canvas.rect(x0 + pad, y0 + pad + search_h - pad / 2, pw - 2 * pad, 1, LINE);
        let list_y = y0 + pad + search_h;
        let mut rows = Vec::new();
        if matches.is_empty() {
            self.label(canvas, "Nada encontrado", sx, list_y + row_h / 2, UI_FONT, Weight::NORMAL, DIM, 0, Some((pw - 2 * pad) as f32));
        }
        for (vi, &mi) in matches.iter().enumerate().skip(top).take(shown) {
            let r = Rect::new(x0 + pad, list_y + row_h * (vi - top) as i32, pw - 2 * pad, row_h);
            if vi == sel {
                canvas.rounded_rect(r.x, r.y, r.w, r.h, self.px(RADIUS_SM), ROW_SEL);
            }
            let (label, keys, ..) = CTX_ITEMS[mi];
            self.label(canvas, label, r.x + self.px(SP3), r.y + r.h / 2, UI_FONT, if vi == sel { Weight::SEMIBOLD } else { Weight::NORMAL }, WHITE, 0, Some((r.w - self.px(110.0)) as f32));
            if !keys.is_empty() {
                self.label(canvas, keys, r.right() - self.px(SP3), r.y + r.h / 2, UI_FONT_XS, Weight::NORMAL, DIM2, 2, None);
            }
            rows.push((r, vi));
        }
        if let Some(c) = self.ctx.as_mut() {
            c.rows = rows;
            c.panel = Rect::new(x0, y0, pw, ph);
        }
    }

    fn paint_slash(&mut self, canvas: &mut Canvas, ox: i32, oy: i32, editor: Rect) {
        let matches = self.slash_matches();
        let sel = self.slash.as_ref().map(|s| s.sel).unwrap_or(0).min(matches.len().saturating_sub(1));
        if let Some(sl) = self.slash.as_mut() {
            sl.sel = sel;
        }
        let (cx, cy, lh) = {
            let tab = self.tab();
            let pos = tab.editor.cursor_position().unwrap_or((0, 0));
            let lh = tab.editor.with_buffer(|b| b.layout_runs().find(|r| r.line_i == tab.editor.cursor().line).map(|r| r.line_height as i32)).unwrap_or(22);
            (ox + pos.0, oy + pos.1, lh)
        };
        let row_h = self.px(MENU_ROW_H);
        let pad = self.px(SP2);
        let n = matches.len().max(1);
        let pw = self.px(MENU_W);
        let ph = pad * 2 + row_h * n as i32;
        let mut px0 = cx.min(editor.right() - pw - self.px(SP2)).max(editor.x + self.px(SP2));
        let mut py0 = cy + lh + self.px(SP1);
        if py0 + ph > editor.bottom() {
            py0 = (cy - ph - self.px(SP1)).max(editor.y);
        }
        px0 = px0.max(0);
        for i in 1..=3 {
            let o = self.px(2.0) * i;
            canvas.rounded_rect(px0 - o / 2, py0 + o / 2, pw + o, ph + o, self.px(RADIUS_LG) + o / 2, white(6));
        }
        canvas.rounded_outline(px0, py0, pw, ph, self.px(RADIUS_LG), BORDER, BLACK);
        if matches.is_empty() {
            self.label(canvas, "Nada encontrado", px0 + pad + self.px(SP3), py0 + pad + row_h / 2, UI_FONT, Weight::NORMAL, DIM, 0, Some((pw - 2 * pad) as f32));
        }
        for (vi, &mi) in matches.iter().enumerate() {
            let r = Rect::new(px0 + pad, py0 + pad + row_h * vi as i32, pw - 2 * pad, row_h);
            if vi == sel {
                canvas.rounded_rect(r.x, r.y, r.w, r.h, self.px(RADIUS_SM), ROW_SEL);
            }
            let (label, key, _) = SLASH_ITEMS[mi];
            self.label(canvas, label, r.x + self.px(SP3), r.y + r.h / 2, UI_FONT, if vi == sel { Weight::SEMIBOLD } else { Weight::NORMAL }, WHITE, 0, Some((r.w - self.px(72.0)) as f32));
            self.label(canvas, key, r.right() - self.px(SP3), r.y + r.h / 2, UI_FONT_XS, Weight::NORMAL, DIM2, 2, None);
        }
    }

    /// Seletor de emoji/símbolos: busca em cima, grade no meio, nome embaixo.
    fn paint_glyphs(&mut self, canvas: &mut Canvas, header_h: i32) {
        let Some(g) = self.glyphs.as_ref() else { return };
        let (kind, query, sel, top) = (g.kind, g.query.clone(), g.sel, g.top);
        let filtered = g.filtered.clone();
        let cell = self.px(GLYPH_CELL);
        let pad = self.px(SP2);
        let search_h = self.px(SEARCH_H);
        let name_h = self.px(SP8);
        let pw = pad * 2 + cell * GLYPH_COLS as i32;
        let ph = pad * 4 + search_h + cell * GLYPH_ROWS as i32 + name_h;
        let panel = Rect::new((canvas.w - pw) / 2, header_h + self.px(SP2), pw, ph);
        for i in 1..=4 {
            let o = self.px(2.0) * i;
            canvas.rounded_rect(panel.x - o / 2, panel.y + o / 2, panel.w + o, panel.h + o, self.px(RADIUS_LG) + o / 2, white(6));
        }
        canvas.rounded_outline(panel.x, panel.y, panel.w, panel.h, self.px(RADIUS_LG), BORDER, BLACK);
        let sr = Rect::new(panel.x + pad, panel.y + pad, panel.w - 2 * pad, search_h);
        canvas.rounded_outline(sr.x, sr.y, sr.w, sr.h, self.px(RADIUS), white(0x66), BLACK);
        let tx = sr.x + self.px(SP3);
        let tcy = sr.y + sr.h / 2;
        let caret_h = self.px(SP4);
        let placeholder = match kind {
            GlyphKind::Emoji => "Buscar emoji… (pt/en)",
            GlyphKind::Symbol => "Buscar símbolo… (seta, check, grau…)",
        };
        if query.is_empty() {
            self.label(canvas, placeholder, tx, tcy, UI_FONT, Weight::NORMAL, DIM, 0, Some((sr.w - self.px(SP6)) as f32));
            canvas.rect(tx, tcy - caret_h / 2, self.px(2.0).max(1), caret_h, WHITE);
        } else {
            let qw = self.label(canvas, &query, tx, tcy, UI_FONT, Weight::NORMAL, WHITE, 0, Some((sr.w - self.px(SP6)) as f32));
            canvas.rect(tx + qw + 1, tcy - caret_h / 2, self.px(2.0).max(1), caret_h, WHITE);
        }
        let gx = panel.x + pad;
        let gy = sr.bottom() + pad;
        let mut cells = Vec::new();
        let all = glyphs(kind);
        let glyph_size = match kind {
            GlyphKind::Emoji => 22.0,
            GlyphKind::Symbol => 20.0,
        };
        if filtered.is_empty() {
            self.label(canvas, "Nada encontrado.", gx + self.px(SP3), gy + cell / 2, UI_FONT, Weight::NORMAL, DIM, 0, None);
        }
        for row in 0..GLYPH_ROWS {
            for col in 0..GLYPH_COLS {
                let fi = (top + row) * GLYPH_COLS + col;
                let Some(&idx) = filtered.get(fi) else { break };
                let r = Rect::new(gx + col as i32 * cell, gy + row as i32 * cell, cell, cell);
                let hovered = r.contains(self.hover.0, self.hover.1);
                if fi == sel {
                    canvas.rounded_rect(r.x, r.y, r.w, r.h, self.px(RADIUS), ROW_SEL);
                } else if hovered {
                    canvas.rounded_rect(r.x, r.y, r.w, r.h, self.px(RADIUS), HOVER);
                }
                let e = &all[idx];
                self.label(canvas, e.text, r.x + r.w / 2, r.y + r.h / 2, glyph_size, Weight::NORMAL, WHITE, 1, None);
                cells.push((r, fi));
            }
        }
        let total_rows = filtered.len().div_ceil(GLYPH_COLS);
        if total_rows > GLYPH_ROWS {
            let track_h = cell * GLYPH_ROWS as i32;
            let thumb_h = (track_h * GLYPH_ROWS as i32 / total_rows as i32).max(self.px(SP4));
            let thumb_y = gy + (track_h - thumb_h) * top as i32 / (total_rows - GLYPH_ROWS).max(1) as i32;
            canvas.rounded_rect(panel.right() - pad / 2 - 2, thumb_y, 3, thumb_h, 1, white(0x50));
        }
        let ny = gy + cell * GLYPH_ROWS as i32 + pad + name_h / 2;
        let name = filtered.get(sel).map(|&i| {
            let e = &all[i];
            let groups: &[&str] = match kind {
                GlyphKind::Emoji => &EMOJI_GROUPS,
                GlyphKind::Symbol => &SYMBOL_GROUPS,
            };
            format!("{}  ·  {}", e.name, groups.get(e.group as usize).copied().unwrap_or(""))
        });
        let count = format!("{}  ·  Enter insere · Esc fecha", filtered.len());
        let cw = self.label(canvas, &count, panel.right() - pad - self.px(SP3), ny, UI_FONT_SM, Weight::NORMAL, DIM2, 2, None);
        if let Some(n) = name {
            let max_w = (pw - 2 * pad - 3 * self.px(SP3) - cw).max(self.px(60.0)) as f32;
            self.label(canvas, &n, gx + self.px(SP3), ny, UI_FONT, Weight::SEMIBOLD, WHITE, 0, Some(max_w));
        }
        if let Some(g) = self.glyphs.as_mut() {
            g.panel = panel;
            g.cells = cells;
        }
    }

    /// Roda de cores: matiz no ângulo, saturação no raio, brilho na barra
    /// (e opacidade na segunda barra, quando escolhe o fundo da nota).
    fn paint_picker(&mut self, canvas: &mut Canvas, footer_y: i32) {
        let Some(pk) = self.picker.as_ref() else { return };
        let (h, sat, v, a, bg_mode) = (pk.h, pk.s, pk.v, pk.a, pk.bg);
        let typed = pk.typed.clone();
        let typed_ok = pk.typed_rgba().is_some();
        let typed_all = pk.typed_all;
        let shown = pk.shown_hex();
        let radius = self.px(WHEEL_R);
        let pad = self.px(SP4);
        let bar_w = self.px(SP4);
        let info_w = self.px(if bg_mode { 176.0 } else { 152.0 });
        let bars = if bg_mode { 2 } else { 1 };
        let pw = pad * (3 + bars) + radius * 2 + bar_w * bars + info_w;
        let hints: &[&str] = if bg_mode {
            &["Fundo da nota", "clique e arraste: ajusta", "hex: clique, cole ou copie", "T: transparente · 0: preto"]
        } else {
            &["clique e arraste: ajusta", "hex: clique, cole ou copie", "0: remover cor"]
        };
        let sw = self.px(48.0);
        let line_h = self.px(18.0);
        let btn_h = self.px(28.0);
        let ph = pad * 2 + (radius * 2).max(sw + self.px(SP3) + hints.len() as i32 * line_h + self.px(SP3) + btn_h);
        let panel = Rect::new((canvas.w - pw) / 2, footer_y - ph - self.px(SP3), pw, ph);
        for i in 1..=4 {
            let o = self.px(2.0) * i;
            canvas.rounded_rect(panel.x - o / 2, panel.y + o / 2, panel.w + o, panel.h + o, self.px(RADIUS_LG) + o / 2, white(6));
        }
        canvas.rounded_outline(panel.x, panel.y, panel.w, panel.h, self.px(RADIUS_LG), BORDER, BLACK);

        // Amostras de cor: pintadas com a cor exata (sem a inversão do tema
        // sobre fundo claro, que trocaria os cinzas).
        let ink = std::mem::replace(&mut canvas.dark_ink, false);
        let (cx, cy) = (panel.x + pad + radius, panel.y + pad + radius);
        let rf = radius as f32;
        for y in (cy - radius - 1)..=(cy + radius + 1) {
            for x in (cx - radius - 1)..=(cx + radius + 1) {
                let dx = (x - cx) as f32;
                let dy = (y - cy) as f32;
                let d = (dx * dx + dy * dy).sqrt();
                let cov = (rf + 0.5 - d).clamp(0.0, 1.0);
                if cov <= 0.0 {
                    continue;
                }
                let hue = dy.atan2(dx).to_degrees().rem_euclid(360.0);
                // Roda sempre visível (com brilho zero ela seria toda preta);
                // o brilho de verdade está na barra e na amostra.
                let (r, g, b) = hsv_to_rgb(hue, (d / rf).min(1.0), v.max(0.6));
                canvas.rect(x, y, 1, 1, rgba(r, g, b, (cov * 255.0) as u8));
            }
        }
        // marcador na roda
        let mx = cx + (h.to_radians().cos() * sat * rf) as i32;
        let my = cy + (h.to_radians().sin() * sat * rf) as i32;
        let mr = self.px(6.0);
        canvas.rounded_outline(mx - mr, my - mr, mr * 2, mr * 2, mr, BLACK, TRANSPARENT);
        canvas.rounded_outline(mx - mr + 1, my - mr + 1, mr * 2 - 2, mr * 2 - 2, mr - 1, WHITE, TRANSPARENT);

        // barra de brilho
        let bar = Rect::new(cx + radius + pad, cy - radius, bar_w, radius * 2);
        for y in bar.y..bar.bottom() {
            let vv = 1.0 - (y - bar.y) as f32 / bar.h as f32;
            let (r, g, b) = hsv_to_rgb(h, sat, vv);
            canvas.rect(bar.x, y, bar.w, 1, rgb(r, g, b));
        }
        let by = bar.y + ((1.0 - v) * bar.h as f32) as i32;
        canvas.rect(bar.x - 2, by - 1, bar.w + 4, 3, BLACK);
        canvas.rect(bar.x - 2, by, bar.w + 4, 1, WHITE);

        let hex = pk_hex(h, sat, v);
        let (r0, g0, b0) = ((hex >> 16) as u8, (hex >> 8) as u8, hex as u8);
        let checker = |canvas: &mut Canvas, r: Rect, cell: i32| {
            canvas.rect(r.x, r.y, r.w, r.h, rgb(0xcc, 0xcc, 0xcc));
            let cell = cell.max(2);
            let mut yy = r.y;
            while yy < r.bottom() {
                let mut xx = r.x + if ((yy - r.y) / cell) % 2 == 0 { 0 } else { cell };
                while xx < r.right() {
                    canvas.rect(xx, yy, cell.min(r.right() - xx), cell.min(r.bottom() - yy), rgb(0x88, 0x88, 0x88));
                    xx += cell * 2;
                }
                yy += cell;
            }
        };
        // barra de opacidade (fundo): xadrez por trás mostra a transparência
        let mut alpha_bar = Rect::default();
        let mut ix = bar.right() + pad;
        if bg_mode {
            alpha_bar = Rect::new(ix, bar.y, bar_w, bar.h);
            checker(canvas, alpha_bar, bar_w / 2);
            for y in alpha_bar.y..alpha_bar.bottom() {
                let aa = 1.0 - (y - alpha_bar.y) as f32 / alpha_bar.h as f32;
                canvas.rect(alpha_bar.x, y, alpha_bar.w, 1, rgba(r0, g0, b0, (aa * 255.0) as u8));
            }
            let ay = alpha_bar.y + ((1.0 - a) * alpha_bar.h as f32) as i32;
            canvas.rect(alpha_bar.x - 2, ay - 1, alpha_bar.w + 4, 3, BLACK);
            canvas.rect(alpha_bar.x - 2, ay, alpha_bar.w + 4, 1, WHITE);
            ix = alpha_bar.right() + pad;
        }

        // amostra + hex + dicas
        let swatch = Rect::new(ix, cy - radius, sw, sw);
        if bg_mode {
            checker(canvas, swatch, sw / 6);
            canvas.rect(swatch.x, swatch.y, sw, sw, rgba(r0, g0, b0, (a * 255.0).round() as u8));
            canvas.stroke_rect(swatch.x, swatch.y, sw, sw, 1, BORDER);
        } else {
            canvas.rounded_rect(swatch.x, swatch.y, sw, sw, self.px(RADIUS), rgb(r0, g0, b0));
        }
        canvas.dark_ink = ink;
        // Campo do hex: clique para editar, colar (Ctrl+V) ou copiar (Ctrl+C).
        let _ = hex;
        let hex_text = format!("#{shown}");
        let hex_color = if typed.is_some() && !typed_ok { DIM } else { WHITE };
        let hb_x = ix + sw + self.px(SP2);
        let hb = Rect::new(hb_x, cy - radius + sw / 2 - self.px(14.0), (panel.right() - pad - hb_x).max(self.px(40.0)), self.px(28.0));
        let focused = typed.is_some();
        let hov_box = hb.contains(self.hover.0, self.hover.1);
        canvas.rounded_rect(hb.x, hb.y, hb.w, hb.h, self.px(RADIUS_SM), white(if focused { 0x1c } else if hov_box { 0x14 } else { 0x0a }));
        canvas.stroke_rect(hb.x, hb.y, hb.w, hb.h, 1, if focused { rgb(0x4d, 0xab, 0xf7) } else { BORDER });
        let tx = hb.x + self.px(SP2);
        let tw = self.text_w_cached(&hex_text, 14.0);
        if focused && typed_all && !shown.is_empty() {
            canvas.rect(tx - 1, hb.y + self.px(5.0), tw + 2, hb.h - self.px(10.0), rgba(0x4d, 0xab, 0xf7, 0x70));
        }
        self.label(canvas, &hex_text, tx, hb.y + hb.h / 2, 14.0, Weight::SEMIBOLD, hex_color, 0, None);
        if focused && !typed_all {
            canvas.rect(tx + tw + 1, hb.y + self.px(6.0), self.px(1.5).max(1), hb.h - self.px(12.0), WHITE);
        }
        let hy = cy - radius + sw + self.px(SP3);
        for (i, t) in hints.iter().enumerate() {
            let (c, wgt) = if bg_mode && i == 0 { (WHITE, Weight::SEMIBOLD) } else { (DIM, Weight::NORMAL) };
            self.label(canvas, t, ix, hy + i as i32 * line_h, UI_FONT_SM, wgt, c, 0, Some(info_w as f32));
        }
        // OK (Enter ou clicar fora também aplicam) e Cancelar (ou Esc).
        let by = panel.bottom() - pad - btn_h;
        let ok_w = self.text_w_cached("OK", UI_FONT_SM) + self.px(SP6);
        let cancel_w = self.text_w_cached("Cancelar", UI_FONT_SM) + self.px(SP4);
        let ok_btn = Rect::new(ix, by, ok_w, btn_h);
        let cancel_btn = Rect::new(ok_btn.right() + self.px(SP2), by, cancel_w, btn_h);
        let hov = self.hover;
        let hot = |r: Rect| r.contains(hov.0, hov.1);
        canvas.rounded_rect(ok_btn.x, ok_btn.y, ok_btn.w, ok_btn.h, self.px(RADIUS_SM), if hot(ok_btn) { white(0xe6) } else { WHITE });
        self.label(canvas, "OK", ok_btn.x + ok_btn.w / 2, ok_btn.y + ok_btn.h / 2, UI_FONT_SM, Weight::SEMIBOLD, BLACK, 1, None);
        canvas.rounded_rect(cancel_btn.x, cancel_btn.y, cancel_btn.w, cancel_btn.h, self.px(RADIUS_SM), if hot(cancel_btn) { white(0x30) } else { white(0x1c) });
        self.label(canvas, "Cancelar", cancel_btn.x + cancel_btn.w / 2, cancel_btn.y + cancel_btn.h / 2, UI_FONT_SM, Weight::SEMIBOLD, WHITE, 1, None);
        if let Some(pk) = self.picker.as_mut() {
            pk.panel = panel;
            pk.center = (cx, cy);
            pk.radius = radius;
            pk.bar = bar;
            pk.alpha_bar = alpha_bar;
            pk.ok_btn = ok_btn;
            pk.cancel_btn = cancel_btn;
            pk.hex_box = hb;
        }
    }

    fn paint_list(&mut self, canvas: &mut Canvas, header_h: i32, panel_out: &mut Rect, rows_out: &mut Vec<(Rect, usize)>) {
        let pad = self.px(SP2);
        let pw = (self.px(PANEL_W)).min(canvas.w - 2 * self.px(SP2));
        let search_h = self.px(SEARCH_H);
        let row_h = self.px(ROW_H);
        let max_rows = 8usize;
        let n = self.filtered.len();
        let visible = n.clamp(1, max_rows);
        if self.list_sel < self.list_top {
            self.list_top = self.list_sel;
        } else if self.list_sel >= self.list_top + visible {
            self.list_top = self.list_sel + 1 - visible;
        }
        let ph = pad * 3 + search_h + row_h * visible as i32;
        let panel = Rect::new(self.px(SP2), header_h + self.px(SP2), pw, ph);
        for i in 1..=4 {
            let o = self.px(2.0) * i;
            canvas.rounded_rect(panel.x - o / 2, panel.y + o / 2, panel.w + o, panel.h + o, self.px(RADIUS_LG) + o / 2, white(6));
        }
        canvas.rounded_outline(panel.x, panel.y, panel.w, panel.h, self.px(RADIUS_LG), BORDER, BLACK);

        let sr = Rect::new(panel.x + pad, panel.y + pad, panel.w - 2 * pad, search_h);
        canvas.rounded_outline(sr.x, sr.y, sr.w, sr.h, self.px(RADIUS), white(0x66), BLACK);
        let tx = sr.x + self.px(SP3);
        let tcy = sr.y + sr.h / 2;
        let caret_h = self.px(SP4);
        if self.query.is_empty() {
            self.label(canvas, "Buscar notas…", tx, tcy, UI_FONT, Weight::NORMAL, DIM, 0, Some((sr.w - self.px(SP6)) as f32));
            canvas.rect(tx, tcy - caret_h / 2, self.px(2.0).max(1), caret_h, WHITE);
        } else {
            let q = self.query.clone();
            let qw = self.label(canvas, &q, tx, tcy, UI_FONT, Weight::NORMAL, WHITE, 0, Some((sr.w - self.px(SP6)) as f32));
            canvas.rect(tx + qw + 1, tcy - caret_h / 2, self.px(2.0).max(1), caret_h, WHITE);
        }

        let ry0 = sr.bottom() + pad;
        if n == 0 {
            let msg = if self.notes.is_empty() { "Nenhuma nota ainda — é só começar a escrever." } else { "Nada encontrado." };
            self.label(canvas, msg, panel.x + pad + self.px(SP3), ry0 + row_h / 2, UI_FONT, Weight::NORMAL, DIM, 0, Some((panel.w - 2 * pad) as f32));
        }
        for (vi, fi) in (self.list_top..(self.list_top + visible).min(n)).enumerate() {
            let r = Rect::new(panel.x + pad, ry0 + row_h * vi as i32, panel.w - 2 * pad, row_h);
            let hovered = r.contains(self.hover.0, self.hover.1);
            if fi == self.list_sel {
                canvas.rounded_rect(r.x, r.y, r.w, r.h, self.px(RADIUS), ROW_SEL);
            } else if hovered {
                canvas.rounded_rect(r.x, r.y, r.w, r.h, self.px(RADIUS), HOVER);
            }
            let ni = self.filtered[fi];
            let title = self.notes[ni].title.clone();
            let sub = if self.notes[ni].preview.is_empty() {
                store::fmt_date(self.notes[ni].modified)
            } else {
                format!("{}  ·  {}", store::fmt_date(self.notes[ni].modified), self.notes[ni].preview)
            };
            let tx = r.x + self.px(SP3);
            let maxw = Some((r.w - self.px(SP6)) as f32);
            self.label(canvas, &title, tx, r.y + self.px(16.0), UI_FONT, Weight::SEMIBOLD, WHITE, 0, maxw);
            self.label(canvas, &sub, tx, r.y + self.px(33.0), UI_FONT_SM, Weight::NORMAL, DIM, 0, maxw);
            rows_out.push((r, fi));
        }
        *panel_out = panel;
    }
}

/// Desenha decorações com deslocamento (ox, oy) e registra áreas clicáveis.
#[allow(clippy::type_complexity)]
fn draw_decos(canvas: &mut Canvas, decos: Vec<Deco>, ox: i32, oy: i32, checkboxes: &mut Vec<(Rect, usize, usize)>, toggles: &mut Vec<(Rect, usize, usize)>, timers: &mut Vec<(Rect, usize)>) {
    for d in decos {
        match d {
            Deco::Tri { rect, open, line, idx } => {
                let r = Rect::new(ox + rect.x, oy + rect.y, rect.w, rect.h);
                let (cx, cy) = (r.x + r.w / 2, r.y + r.h / 2);
                let d = r.w * 3 / 10;
                let pts = if open {
                    [(cx - d, cy - d / 2), (cx + d, cy - d / 2), (cx, cy + d / 2 + 1)]
                } else {
                    [(cx - d / 2, cy - d), (cx - d / 2, cy + d), (cx + d / 2 + 1, cy)]
                };
                canvas.triangle(pts, ICON);
                toggles.push((r, line, idx));
            }
            Deco::Rect { x, y, w, h, r, c } => canvas.rounded_rect(ox + x, oy + y, w, h, r, c),
            Deco::Line { x0, y0, x1, y1, t, c } => {
                if y0 == y1 {
                    canvas.rect(ox + x0.min(x1), oy + y0 - t / 2, (x1 - x0).abs(), t, c);
                } else if x0 == x1 {
                    canvas.rect(ox + x0 - t / 2, oy + y0.min(y1), t, (y1 - y0).abs(), c);
                } else {
                    canvas.line(ox + x0, oy + y0, ox + x1, oy + y1, t, c);
                }
            }
            Deco::Check { rect, checked, line, idx } => {
                let r = Rect::new(ox + rect.x, oy + rect.y, rect.w, rect.h);
                let radius = (r.w / 4).max(2);
                if checked {
                    canvas.rounded_rect(r.x, r.y, r.w, r.h, radius, WHITE);
                    let t = (r.w / 7).max(2);
                    let (x0, y0) = (r.x + r.w * 22 / 100, r.y + r.h * 52 / 100);
                    let (x1, y1) = (r.x + r.w * 42 / 100, r.y + r.h * 72 / 100);
                    let (x2, y2) = (r.x + r.w * 78 / 100, r.y + r.h * 30 / 100);
                    canvas.line(x0, y0, x1, y1, t, BLACK);
                    canvas.line(x1, y1, x2, y2, t, BLACK);
                } else {
                    canvas.rounded_ring(r.x, r.y, r.w, r.h, radius, 1.0, white(0xaa));
                }
                checkboxes.push((r, line, idx));
            }
            // Coletada à parte em `paint` (desenhada por cima de todas as páginas).
            Deco::FullRule { .. } => {}
            Deco::Timer { rect, line, track: (x, y, w), frac, running } => {
                // Rodando/pausado: pílula translúcida por cima do `⏱ 25m` que
                // se enche da esquerda conforme o tempo passa. Parado: sublinhado
                // apagado (dá para clicar).
                let r = Rect::new(ox + rect.x, oy + rect.y, rect.w, rect.h);
                if let Some(f) = frac {
                    let (bg, fg) = if running { (white(0x1c), white(0x30)) } else { (white(0x10), white(0x18)) };
                    canvas.rounded_rect(r.x, r.y, r.w, r.h, r.h / 2, bg);
                    let fw = (r.w as f32 * f.clamp(0.0, 1.0)).round() as i32;
                    let clip = canvas.clip();
                    canvas.set_clip(Rect::new(r.x, r.y, fw, r.h).intersect(&clip));
                    canvas.rounded_rect(r.x, r.y, r.w, r.h, r.h / 2, fg);
                    canvas.set_clip(clip);
                } else {
                    let _ = running;
                    canvas.rect(ox + x, oy + y, w, (rect.h / 16).max(1), white(0x30));
                }
                timers.push((Rect::new(ox + rect.x, oy + rect.y, rect.w, rect.h), line));
            }
        }
    }
}

/// Decorações Markdown a partir das posições reais dos glifos.
/// `rows`: linhas do buffer principal desenhadas como faixa de imagem (sem decoração aqui).
/// `full`: de onde a onde (x) vai a régua `___` (a tela toda no buffer principal).
#[allow(clippy::too_many_arguments)]
fn collect_decos(b: &Buffer, lines: &[&md::LineInfo], font_px: f32, text_w: f32, scale: i32, map: &[usize], shift: &[i32], rows: &[usize], full: (f32, f32)) -> Vec<Deco> {
    let mut out = Vec::new();
    let s = scale as f32;
    let thin = (1.0 * s).round().max(1.0) as i32;
    let mut quote_xs: (usize, Vec<i32>) = (usize::MAX, Vec::new());
    let mut last_xs: Vec<i32> = Vec::new();
    {
        for run in b.layout_runs() {
            let Some(info) = lines.get(run.line_i).copied() else { continue };
            let abs_line = map.get(run.line_i).copied().unwrap_or(run.line_i);
            let in_main = map.is_empty();
            if info.folded || info.draw.is_some() || (in_main && (info.col.is_some() || rows.contains(&abs_line) || matches!(info.block, Block::ColStart | Block::ColSep | Block::ColEnd))) {
                continue;
            }
            let dy = shift.get(abs_line).copied().unwrap_or(0);
            let top = run.line_top as i32 + dy;
            let line_y = run.line_y + dy as f32;
            let h = run.line_height as i32;
            let glyph_at = |idx: usize| run.glyphs.iter().find(|g| g.start == idx);
            match info.block {
                Block::Rule if info.full_rule && in_main => out.push(Deco::FullRule { y: top + h / 2, t: thin }),
                Block::Rule => {
                    let (x0, x1) = if info.full_rule { (full.0 as i32, full.1 as i32) } else { (0, text_w as i32) };
                    out.push(Deco::Line { x0, y0: top + h / 2, x1, y1: top + h / 2, t: thin, c: white(0x40) });
                }
                Block::Code | Block::Fence => {
                    let x = -(12.0 * s) as i32;
                    out.push(Deco::Line { x0: x, y0: top, x1: x, y1: top + h, t: (2.0 * s) as i32, c: white(0x30) });
                }
                _ => {}
            }
            if !info.quotes.is_empty() {
                if quote_xs.0 != run.line_i {
                    let xs: Vec<i32> = info.quotes.iter().filter_map(|&q| glyph_at(q).map(|g| (g.x + g.w * 0.3) as i32)).collect();
                    quote_xs = (run.line_i, xs);
                }
                for &x in &quote_xs.1 {
                    out.push(Deco::Line { x0: x, y0: top, x1: x, y1: top + h, t: (3.0 * s) as i32, c: white(0x55) });
                }
            }
            if let (Block::Toggle(open), Some(idx)) = (info.block, info.toggle_idx) {
                if let Some(g) = glyph_at(idx) {
                    let side = (font_px * 0.9).round() as i32;
                    let cx = (g.x + g.w / 2.0) as i32;
                    let cy = (line_y - font_px * 0.32) as i32;
                    out.push(Deco::Tri { rect: Rect::new(cx - side / 2, cy - side / 2, side, side), open, line: abs_line, idx });
                }
            }
            if let Some(idx) = info.bullet {
                if info.checkbox.is_none() {
                    if let Some(g) = glyph_at(idx) {
                        let d = (font_px * 0.4).round().max(4.0) as i32;
                        let cx = (g.x + g.w / 2.0) as i32;
                        let cy = (line_y - font_px * 0.33) as i32;
                        out.push(Deco::Rect { x: cx - d / 2, y: cy - d / 2, w: d, h: d, r: d / 2, c: WHITE });
                    }
                }
            }
            if let Some((idx, checked)) = info.checkbox {
                if let (Some(g0), Some(g1)) = (glyph_at(idx), glyph_at(idx + 2)) {
                    let side = (font_px * 0.95).round() as i32;
                    let cx = ((g0.x + g1.x + g1.w) / 2.0) as i32;
                    let cy = (line_y - font_px * 0.32) as i32;
                    out.push(Deco::Check { rect: Rect::new(cx - side / 2, cy - side / 2, side, side), checked, line: abs_line, idx });
                }
            }
            if let Some(t) = &info.timer {
                let g1 = run.glyphs.iter().find(|g| g.end == t.dur_end);
                if let (Some(g0), Some(g1)) = (glyph_at(t.at), g1) {
                    let (x0, x1) = (g0.x as i32, (g1.x + g1.w) as i32);
                    let pad = (font_px * 0.3) as i32;
                    let lpad = (font_px * 0.12) as i32;
                    let rect = Rect::new(x0 - lpad, (line_y - font_px * 0.98) as i32, x1 - x0 + lpad + pad, (font_px * 1.3) as i32);
                    let now = agenda::now();
                    let total = t.secs.max(1) as f32;
                    let (frac, running) = match t.state {
                        agenda::TState::Run(sod) => (Some(1.0 - (agenda::resolve_clock(sod, now) - now).max(0) as f32 / total), true),
                        agenda::TState::Pause(left) => (Some(1.0 - left as f32 / total), false),
                        agenda::TState::Idle => (None, false),
                    };
                    out.push(Deco::Timer { rect, line: abs_line, track: (x0, (line_y + font_px * 0.2) as i32, x1 - x0), frac, running });
                }
            }
            if map.is_empty() && matches!(info.block, Block::Table | Block::TableSep) {
                // No buffer principal a tabela é desenhada por células (paint).
            } else if info.block == Block::TableSep {
                if let (Some(&first), Some(&last)) = (last_xs.first(), last_xs.last()) {
                    out.push(Deco::Line { x0: first, y0: top + h / 2, x1: last, y1: top + h / 2, t: thin, c: white(0x66) });
                }
            } else if !info.pipes.is_empty() {
                let xs: Vec<i32> = info.pipes.iter().filter_map(|&p| glyph_at(p).map(|g| (g.x + g.w / 2.0) as i32)).collect();
                if let (Some(&first), Some(&last)) = (xs.first(), xs.last()) {
                    for &x in &xs {
                        out.push(Deco::Line { x0: x, y0: top, x1: x, y1: top + h, t: thin, c: GRID });
                    }
                    let is_table = |i: Option<&md::LineInfo>| matches!(i.map(|l| l.block), Some(Block::Table | Block::TableSep));
                    let prev_is_table = run.line_i > 0 && is_table(lines.get(run.line_i - 1).copied());
                    if !prev_is_table {
                        out.push(Deco::Line { x0: first, y0: top, x1: last, y1: top, t: thin, c: GRID });
                    }
                    let next_is_sep = matches!(lines.get(run.line_i + 1).map(|l| l.block), Some(Block::TableSep));
                    if !next_is_sep {
                        out.push(Deco::Line { x0: first, y0: top + h - thin, x1: last, y1: top + h - thin, t: thin, c: GRID });
                    }
                }
                last_xs = xs;
            }
        }
    }
    out
}

// =====================================================================
// App: objetos Wayland + eventos.
// =====================================================================

struct App {
    conn: Connection,
    qh: QueueHandle<App>,
    loop_handle: LoopHandle<'static, App>,
    registry_state: RegistryState,
    seat_state: SeatState,
    output_state: OutputState,
    compositor: CompositorState,
    shm: Shm,
    pool: SlotPool,
    window: Window,
    activation: Option<ActivationState>,
    ddm: Option<DataDeviceManagerState>,
    data_device: Option<DataDevice>,
    psm: Option<PrimarySelectionManagerState>,
    primary_device: Option<PrimarySelectionDevice>,
    seat: Option<wl_seat::WlSeat>,
    keyboard: Option<wl_keyboard::WlKeyboard>,
    pointer: Option<ThemedPointer>,
    cursor_icon: CursorIcon,
    copy_source: Option<CopyPasteSource>,
    primary_source: Option<PrimarySelectionSource>,
    clipboard_text: Arc<String>,
    primary_text: Arc<String>,

    /// Dois quadros (troca alternada) e um terceiro só se o compositor
    /// segurar os dois; o pool tem exatamente o tamanho dos quadros em uso.
    buffers: [Option<smithay_client_toolkit::shm::slot::Buffer>; 3],
    pool_frame: usize,
    configured: bool,
    exit: bool,
    frame_pending: bool,
    needs_redraw: bool,
    /// Algo além do rodapé mudou desde o último quadro inteiro.
    body_dirty: bool,
    /// Geração do conteúdo acima do rodapé, e a que cada quadro do pool tem:
    /// o tique do timer só repinta o rodapé num quadro que já está em dia.
    body_gen: u64,
    slot_gen: [u64; 3],
    /// Degraus de progresso dos timers rodando no último quadro inteiro.
    timer_sig: u64,
    /// Quadro do pool que está na tela (o último enviado).
    shown_slot: usize,
    /// Último quadro inteiro desenhado e o timer que apara a memória depois de um tempo parado.
    last_draw: Instant,
    idle_token: Option<RegistrationToken>,
    pending_token: Option<String>,
    modifiers: Modifiers,
    /// Região opaca enviada: `Some(true)` = nenhuma (fundo transparente).
    pool_alpha: Option<bool>,
    last_serial: u32,
    pointer_pos: (f64, f64),
    pointer_down: bool,
    img_drag: Option<ImgDrag>,
    img_move: Option<ImgMove>,
    last_click: (Instant, (f64, f64), u32),
    /// Cliques no desenho (para o duplo clique).
    draw_clicks: (Instant, (i32, i32), u32),
    compose: Option<xkb::compose::State>,
    blink_token: Option<RegistrationToken>,
    blink_until: Instant,
    autosave_token: Option<RegistrationToken>,
    /// Relógio da agenda: 1 s com timer rodando, 30 s sem (eventos).
    agenda_token: Option<RegistrationToken>,
    first_draw: bool,
    test_input: String,

    ui: Ui,
}

fn main() {
    START.get_or_init(Instant::now);
    trace("main");

    if activate_existing() {
        trace("instância existente ativada");
        return;
    }
    let listener = bind_socket();

    // Fontes curadas carregam numa thread enquanto conectamos ao Wayland.
    let font_thread = std::thread::spawn(curated_db);

    let conn = match Connection::connect_to_env() {
        Ok(c) => c,
        Err(_) => {
            no_wayland();
            std::process::exit(1);
        }
    };
    let (globals, event_queue) = registry_queue_init(&conn).expect("registry");
    let qh: QueueHandle<App> = event_queue.handle();
    let mut event_loop: EventLoop<App> = EventLoop::try_new().expect("event loop");
    let loop_handle = event_loop.handle();
    WaylandSource::new(conn.clone(), event_queue).insert(loop_handle.clone()).expect("wayland source");

    let compositor = CompositorState::bind(&globals, &qh).expect("wl_compositor");
    let xdg_shell = XdgShell::bind(&globals, &qh).expect("xdg_wm_base");
    let shm = Shm::bind(&globals, &qh).expect("wl_shm");
    let activation = ActivationState::bind(&globals, &qh).ok();
    let ddm = DataDeviceManagerState::bind(&globals, &qh).ok();
    let psm = PrimarySelectionManagerState::bind(&globals, &qh).ok();

    let store = Store::open().expect("não foi possível criar o diretório de notas");
    let state = store.load_state();

    let surface = compositor.create_surface(&qh);
    let window = xdg_shell.create_window(surface, WindowDecorations::RequestServer, &qh);
    window.set_title("Fast Notes");
    window.set_app_id(APP_ID);
    window.set_min_size(Some((360, 240)));
    window.commit();
    trace("wayland conectado");

    let curated = font_thread.join().ok().flatten();
    let fonts_full = curated.is_none();
    let font_system = make_font_system(curated.unwrap_or_else(full_db));
    trace(if fonts_full { "fontes do sistema carregadas" } else { "fontes curadas carregadas" });

    let compose = {
        let ctx = xkb::Context::new(xkb::CONTEXT_NO_FLAGS);
        let locale = std::env::var("LC_ALL")
            .or_else(|_| std::env::var("LC_CTYPE"))
            .or_else(|_| std::env::var("LANG"))
            .unwrap_or_else(|_| "C".to_string());
        xkb::compose::Table::new_from_locale(&ctx, std::ffi::OsStr::new(&locale), xkb::compose::COMPILE_NO_FLAGS)
            .ok()
            .map(|t| xkb::compose::State::new(&t, xkb::compose::STATE_NO_FLAGS))
    };

    let pool_frame = (state.width * state.height * 4) as usize;
    let pool = SlotPool::new(pool_frame * 2, &shm).expect("shm pool");

    let mut ui = Ui {
        font_system,
        swash: SwashCache::new(),
        fonts_full,
        fonts_loading: false,
        font_probe: HashSet::new(),
        tabs: Vec::new(),
        active: 0,
        width: state.width,
        height: state.height,
        scale: 1,
        zoom: state.zoom.clamp(ZOOM_MIN, ZOOM_MAX),
        csd: false,
        focused: false,
        cursor_visible: true,
        hover: (-1, -1),
        hits: Hits::default(),
        col_hover: None,
        img_sel: None,
        img_hover: None,
        img_ghost: None,
        col_drag: None,
        page_em: state.page_em.clamp(PAGE_MIN_EM, PAGE_MAX_EM),
        ctx: None,
        page_drag: None,
        page_hover: None,
        line_hover: None,
        line_drag: None,
        bar_drag: None,
        page_trash_armed: None,
        traced: false,
        prof: Prof::new(),
        labels: Vec::new(),
        mem_tab: usize::MAX,
        draw_ed: None,
        draw_last: None,
        draw_texts: Vec::new(),
        glyphs: None,
        images: ImageCache::new(store.base_dir.clone()),
        store,
        list_open: false,
        notes: Vec::new(),
        filtered: Vec::new(),
        query: String::new(),
        list_sel: 0,
        list_top: 0,
        picker: None,
        slash: None,
    };
    // Reabre as abas da sessão anterior; senão a última nota; senão a mais recente.
    let mut opened: Vec<PathBuf> = state.tabs.iter().map(|n| ui.store.notes_dir.join(n)).filter(|p| p.is_file()).collect();
    if opened.is_empty() {
        if let Some(p) = state.last.map(|n| ui.store.notes_dir.join(n)).filter(|p| p.is_file()) {
            opened.push(p);
        } else if let Some(n) = ui.store.list().into_iter().next() {
            opened.push(n.path);
        }
    }
    for p in &opened {
        ui.open_in_tab(Some(p.clone()));
    }
    if ui.tabs.is_empty() {
        ui.open_in_tab(None);
    }
    ui.active = state.active.min(ui.tabs.len() - 1);
    ui.persist_state();
    trace("notas carregadas");

    let mut app = App {
        conn: conn.clone(),
        qh: qh.clone(),
        loop_handle: loop_handle.clone(),
        registry_state: RegistryState::new(&globals),
        seat_state: SeatState::new(&globals, &qh),
        output_state: OutputState::new(&globals, &qh),
        compositor,
        shm,
        pool,
        window,
        activation,
        ddm,
        data_device: None,
        psm,
        primary_device: None,
        seat: None,
        keyboard: None,
        pointer: None,
        cursor_icon: CursorIcon::Default,
        copy_source: None,
        primary_source: None,
        clipboard_text: Arc::new(String::new()),
        primary_text: Arc::new(String::new()),
        buffers: [None, None, None],
        pool_frame,
        configured: false,
        exit: false,
        frame_pending: false,
        needs_redraw: false,
        body_dirty: true,
        body_gen: 0,
        slot_gen: [u64::MAX; 3],
        timer_sig: 0,
        shown_slot: 0,
        last_draw: Instant::now(),
        idle_token: None,
        pending_token: std::env::var("XDG_ACTIVATION_TOKEN").ok().filter(|t| !t.is_empty()),
        modifiers: Modifiers::default(),
        pool_alpha: None,
        last_serial: 0,
        pointer_pos: (0.0, 0.0),
        pointer_down: false,
        img_drag: None,
        img_move: None,
        last_click: (Instant::now() - Duration::from_secs(10), (0.0, 0.0), 0),
        draw_clicks: (Instant::now() - Duration::from_secs(10), (0, 0), 0),
        compose,
        blink_token: None,
        blink_until: Instant::now(),
        autosave_token: None,
        agenda_token: None,
        first_draw: true,
        test_input: String::new(),
        ui,
    };

    if let Some(listener) = listener {
        loop_handle
            .insert_source(Generic::new(listener, Interest::READ, Mode::Level), |_, listener, app| {
                // SAFETY: só lemos do listener; ele continua vivo no source.
                let listener = unsafe { listener.get_mut() };
                while let Ok((mut stream, _)) = listener.accept() {
                    let _ = stream.set_read_timeout(Some(Duration::from_millis(300)));
                    let mut line = String::new();
                    let _ = stream.read_to_string(&mut line);
                    let token = line.trim().strip_prefix("activate").map(str::trim).unwrap_or("");
                    app.activate(token);
                }
                Ok(PostAction::Continue)
            })
            .expect("socket source");
    }

    // Banco completo de fontes só se alguma nota aberta precisar dele.
    app.ensure_fonts_for_tabs();
    app.kick_agenda();

    // Notas mudadas fora do app (bot do Telegram, outro editor) → recarrega a aba.
    if let Some(f) = watch_notes(&app.ui.store.notes_dir) {
        let _ = loop_handle.insert_source(Generic::new(f, Interest::READ, Mode::Level), |_, f, app| {
            // SAFETY: só lemos do fd do inotify; ele continua vivo no source.
            let names = read_inotify(unsafe { f.get_mut() });
            if !names.is_empty() {
                app.on_disk_change(&names);
            }
            Ok(PostAction::Continue)
        });
    }

    // `FASTNOTES_TEST_FIFO=caminho` lê comandos de teste (eventos sintéticos) de um FIFO.
    if let Some(path) = std::env::var_os("FASTNOTES_TEST_FIFO") {
        if let Ok(f) = std::fs::OpenOptions::new().read(true).write(true).open(&path) {
            let _ = loop_handle.insert_source(Generic::new(f, Interest::READ, Mode::Level), |_, f, app| {
                // SAFETY: só lemos do FIFO; ele continua vivo no source.
                let f = unsafe { f.get_mut() };
                let mut buf = [0u8; 4096];
                let n = f.read(&mut buf).unwrap_or(0);
                app.test_input.push_str(&String::from_utf8_lossy(&buf[..n]));
                while let Some(i) = app.test_input.find('\n') {
                    let line = app.test_input[..i].to_string();
                    app.test_input.drain(..=i);
                    app.test_command(&line);
                }
                Ok(PostAction::Continue)
            });
        }
    }

    loop {
        if let Err(e) = event_loop.dispatch(None, &mut app) {
            eprintln!("erro no loop de eventos: {e}");
            break;
        }
        if app.exit {
            break;
        }
        if app.needs_redraw && !app.frame_pending && app.configured {
            app.draw();
        }
    }
    app.ui.save_all();
    app.ui.persist_state();
}

impl App {
    /// Comandos do gancho de teste: `mods ctrl,shift` · `key <keysym>` · `text <utf8>` ·
    /// `move x y` · `press|release left|middle` · `scroll <px>`.
    fn test_command(&mut self, line: &str) {
        let t0 = Instant::now();
        self.test_command_inner(line);
        prof_add(&mut self.ui.prof, P_INPUT, t0);
    }

    fn test_command_inner(&mut self, line: &str) {
        let (cmd, arg) = line.split_once(' ').unwrap_or((line, ""));
        let btn = |a: &str| match a {
            "middle" => BTN_MIDDLE,
            "right" => BTN_RIGHT,
            _ => BTN_LEFT,
        };
        match cmd {
            "mods" => {
                let mut m = Modifiers::default();
                for part in arg.split(',') {
                    match part.trim() {
                        "ctrl" => m.ctrl = true,
                        "shift" => m.shift = true,
                        "alt" => m.alt = true,
                        _ => {}
                    }
                }
                self.modifiers = m;
            }
            "key" => {
                let keysym = xkb::keysym_from_name(arg.trim(), xkb::KEYSYM_NO_FLAGS);
                let utf8 = xkb::keysym_to_utf8(keysym);
                let utf8 = utf8.trim_end_matches('\0').to_string();
                let raw_code = match arg.trim() {
                    "0" => 11,
                    d if d.len() == 1 && d.as_bytes()[0].is_ascii_digit() => (d.as_bytes()[0] - b'0' + 1) as u32,
                    _ => 0,
                };
                let ev = KeyEvent { time: 0, raw_code, keysym, utf8: (!utf8.is_empty()).then_some(utf8) };
                self.on_key(&ev);
            }
            "text" => {
                for c in arg.chars() {
                    let ev = KeyEvent { time: 0, raw_code: 0, keysym: Keysym::from_char(c), utf8: Some(c.to_string()) };
                    self.on_key(&ev);
                }
            }
            "move" => {
                let mut it = arg.split_whitespace().filter_map(|v| v.parse::<f64>().ok());
                if let (Some(x), Some(y)) = (it.next(), it.next()) {
                    self.pointer_pos = (x, y);
                    self.on_pointer_motion();
                }
            }
            // `paste texto`: como colar do clipboard (`\n` vira quebra de linha).
            "paste" => self.paste_done(arg.replace("\\n", "\n").into_bytes(), PasteKind::Text),
            "press" => self.on_pointer_press(btn(arg.trim()), self.last_serial),
            "release" => self.on_pointer_release(btn(arg.trim())),
            "scroll" => self.on_scroll(arg.trim().parse().unwrap_or(0.0)),
            "hscroll" => self.on_hscroll(arg.trim().parse().unwrap_or(0.0)),
            "resize" => {
                if let Some((w, h)) = arg.split_once(' ') {
                    self.ui.width = w.trim().parse().unwrap_or(self.ui.width);
                    self.ui.height = h.trim().parse().unwrap_or(self.ui.height);
                    self.request_redraw();
                }
            }
            _ => {}
        }
        // Movimento do mouse pede redesenho só quando algo muda (como no uso real).
        if cmd != "move" {
            self.request_redraw();
        }
    }

    fn activate(&mut self, token: &str) {
        if !token.is_empty() {
            if let Some(a) = &self.activation {
                a.activate::<App>(self.window.wl_surface(), token.to_string());
            }
        }
        self.request_redraw();
    }

    /// Carrega o banco completo de fontes em 2º plano se `text` tiver algum
    /// caractere fora das fontes curadas.
    fn ensure_fonts(&mut self, text: &str) {
        if !self.ui.text_needs_full_fonts(text) {
            return;
        }
        self.ui.fonts_loading = true;
        trace("caractere fora das fontes curadas: carregando fontes do sistema");
        let (tx, rx) = channel::channel::<fontdb::Database>();
        std::thread::spawn(move || {
            let _ = tx.send(full_db());
        });
        let _ = self.loop_handle.insert_source(rx, |ev, _, app| {
            if let channel::Event::Msg(db) = ev {
                app.swap_fonts(db);
            }
        });
    }

    fn ensure_fonts_for_tabs(&mut self) {
        if self.ui.fonts_full || self.ui.fonts_loading {
            return;
        }
        let texts: Vec<String> = self.ui.tabs.iter().map(|t| t.text()).collect();
        for t in &texts {
            self.ensure_fonts(t);
        }
    }

    fn swap_fonts(&mut self, db: fontdb::Database) {
        self.ui.font_system = make_font_system(db);
        self.ui.swash = SwashCache::new();
        self.ui.labels.clear();
        self.ui.draw_texts.clear();
        self.ui.fonts_full = true;
        self.ui.fonts_loading = false;
        // Os buffers já moldados (inclusive os guardados em cache de tabelas,
        // colunas e imagens) apontam para fontes do banco antigo: refaz tudo.
        let fp = self.ui.font_px();
        let Ui { font_system, images, tabs, .. } = &mut self.ui;
        for t in tabs.iter_mut() {
            for page in &mut t.pages {
                page.editor.with_buffer_mut(|b| {
                    for l in &mut b.lines {
                        l.reset();
                    }
                    b.set_redraw(true);
                });
                page.tables.clear();
                page.columns.clear();
                page.img_rows.clear();
                page.attr_keys.clear();
                page.tables_key = 0;
                page.restyle(font_system, images, fp);
            }
        }
        trace("fontes do sistema carregadas (2º plano)");
        self.request_redraw();
    }

    // ---------- redesenho ----------

    fn request_redraw(&mut self) {
        self.body_dirty = true;
        self.request_tick_redraw();
    }

    /// Redesenho em que só o rodapé muda (contagem do timer): `draw` repinta
    /// só ele quando o quadro livre já tem o resto em dia.
    ///
    /// Nada é pintado aqui: o laço principal pinta um quadro ao fim de cada
    /// lote de eventos (várias teclas ou movimentos do mouse viram um quadro
    /// só, e o pisca do cursor pedido junto com a tecla não pinta de novo).
    fn request_tick_redraw(&mut self) {
        if self.configured {
            self.needs_redraw = true;
        }
    }

    fn draw(&mut self) {
        if self.ui.draw_ed.as_ref().is_some_and(|d| d.tab != self.ui.active || d.page != self.ui.tab().cur || self.ui.list_open) {
            self.draw_exit();
        }
        let scale = self.ui.scale.max(1);
        let width = (self.ui.width as i32 * scale).max(1);
        let height = (self.ui.height as i32 * scale).max(1);
        let stride = width * 4;
        let frame_len = (height * stride) as usize;
        let App { pool, pool_frame, pool_alpha, buffers, shm, ui, window, qh, needs_redraw, compositor, body_dirty, body_gen, slot_gen, .. } = self;

        // O pool do wl_shm só cresce (a biblioteca dobra o tamanho a cada
        // alocação que não cabe). Para a memória ficar em exatamente dois
        // quadros, o pool é recriado quando o tamanho da janela muda.
        let alpha = ui.wants_alpha();
        let resized = *pool_frame != frame_len;
        if resized {
            *pool = SlotPool::new(frame_len * 2, shm).expect("shm pool");
            *pool_frame = frame_len;
        }
        if resized {
            *buffers = [None, None, None];
            *slot_gen = [u64::MAX; 3];
        }
        // Os quadros são sempre ARGB: o KWin só decide se a janela tem canal
        // alfa quando ela aparece, então uma nota que fica transparente depois
        // continuaria preta com XRGB. Quem diz que é opaca é a região opaca
        // (o compositor não mistura nada nela, como com XRGB).
        if resized || *pool_alpha != Some(alpha) {
            *pool_alpha = Some(alpha);
            if alpha {
                // Fundo transparente: o compositor mistura com o que está atrás.
                window.wl_surface().set_opaque_region(None);
            } else if let Ok(region) = Region::new(compositor) {
                // Janela opaca: o compositor não precisa misturar (blend) nada.
                region.add(0, 0, ui.width as i32, ui.height as i32);
                window.wl_surface().set_opaque_region(Some(region.wl_region()));
            }
        }
        // O quadro que está na tela, se o compositor já o devolveu (com wl_shm
        // ele copia na hora): já tem o conteúdo atual, então o tique do timer
        // só repinta o rodapé, e o outro quadro pode ficar sem memória.
        let shown = self.shown_slot;
        let mut chosen = buffers[shown].as_ref().filter(|b| pool.canvas(*b).is_some()).map(|_| shown);
        for (i, slot) in buffers.iter().enumerate().take(2).filter(|_| chosen.is_none()) {
            let free = match slot {
                None => true,
                Some(b) => pool.canvas(b).is_some(),
            };
            if free {
                chosen = Some(i);
                break;
            }
        }
        // O compositor pode segurar dois quadros ao mesmo tempo; nesse caso
        // (raro) o pool cresce para exatamente três.
        let i = match chosen {
            Some(i) => i,
            None => {
                if buffers[2].as_ref().is_some_and(|b| pool.canvas(b).is_none()) {
                    // Três quadros presos: o frame callback pendente redesenha.
                    *needs_redraw = true;
                    return;
                }
                let _ = pool.resize(frame_len * 3);
                2
            }
        };
        if buffers[i].is_none() {
            slot_gen[i] = u64::MAX;
        }
        let buf = buffers[i].get_or_insert_with(|| {
            pool.create_buffer(width, height, stride, wl_shm::Format::Argb8888).expect("create buffer").0
        });
        let canvas_bytes = pool.canvas(buf).expect("quadro livre");
        let mut canvas = Canvas::new(canvas_bytes, width, height);
        canvas.dark_ink = wants_dark_ink(ui.bg());
        let t0 = Instant::now();
        if std::mem::take(body_dirty) {
            *body_gen += 1;
        }
        // Só o rodapé mudou e este quadro já tem o resto atual (painéis abertos
        // podem cobrir o rodapé: aí redesenha tudo).
        let overlay = ui.list_open || ui.picker.is_some() || ui.glyphs.is_some() || ui.slash.is_some() || ui.ctx.is_some();
        let footer_only = slot_gen[i] == *body_gen && !overlay;
        let footer_h = (FOOTER_H * scale as f32).round() as i32;
        if footer_only {
            ui.paint_footer(&mut canvas);
        } else {
            ui.paint(&mut canvas);
            slot_gen[i] = *body_gen;
        }
        prof_add(&mut ui.prof, P_FRAME, t0);
        let t0 = Instant::now();
        // `FASTNOTES_SNAPSHOT=arquivo.ppm` grava o último quadro (para testes).
        if let Some(path) = SNAPSHOT.get_or_init(|| std::env::var_os("FASTNOTES_SNAPSHOT")) {
            let mut out = format!("P6\n{width} {height}\n255\n").into_bytes();
            for px in canvas_bytes.chunks_exact(4) {
                out.extend_from_slice(&[px[2], px[1], px[0]]);
            }
            let _ = std::fs::write(path, out);
        }
        prof_add(&mut ui.prof, P_SNAPSHOT, t0);
        if let Some(p) = &mut ui.prof {
            p.frame_done();
        }

        let surface = window.wl_surface();
        if footer_only {
            surface.damage_buffer(0, height - footer_h, width, footer_h);
        } else {
            surface.damage_buffer(0, 0, width, height);
        }
        surface.frame(qh, FrameCallbackData(surface.clone()));
        buf.attach_to(surface).expect("attach");
        window.commit();
        self.frame_pending = true;
        self.shown_slot = i;
        if !footer_only {
            self.last_draw = Instant::now();
        }
        if self.idle_token.is_none() {
            self.idle_token = self
                .loop_handle
                .insert_source(Timer::from_duration(IDLE_TRIM), |_, _, app| {
                    let quiet = app.last_draw.elapsed();
                    if quiet < IDLE_TRIM {
                        return TimeoutAction::ToDuration(IDLE_TRIM - quiet);
                    }
                    app.idle_token = None;
                    app.idle_trim();
                    TimeoutAction::Drop
                })
                .ok();
        }
        self.needs_redraw = false;
        if self.first_draw {
            self.first_draw = false;
            trace("primeiro quadro enviado");
        }
    }

    /// Parado há `IDLE_TRIM`: devolve ao sistema o quadro que não está na tela
    /// (refeito no próximo desenho), as páginas lidas dos arquivos de fonte
    /// (relidas do cache de disco quando preciso) e a memória livre do alocador.
    fn idle_trim(&mut self) {
        let App { pool, buffers, slot_gen, shown_slot, .. } = self;
        for (j, slot) in buffers.iter().enumerate() {
            let Some(b) = slot else { continue };
            if j == *shown_slot || b.canvas(pool).is_none() {
                continue;
            }
            let data = pool.raw_data_mut(&b.slot());
            // SAFETY: faixa alinhada a páginas dentro do quadro mapeado, que o
            // compositor já devolveu; depois disso ela é lida como zeros e o
            // quadro é marcado para ser redesenhado por inteiro.
            unsafe { release_pages(data.as_mut_ptr(), data.len(), libc::MADV_REMOVE) };
            slot_gen[j] = u64::MAX;
        }
        release_font_pages();
        // SAFETY: só devolve ao sistema páginas livres do alocador (glibc).
        unsafe {
            libc::malloc_trim(0);
        }
    }

    // ---------- desenho ----------

    /// `/desenho`: bloco novo abaixo da linha atual, já em edição (retângulo).
    fn insert_drawing(&mut self) {
        let tab = self.ui.tab();
        let cur = tab.editor.cursor();
        let text = tab.line_text(cur.line);
        let block = format!("{} {}\n```", draw::FENCE, draw::DEFAULT_H as i32);
        let start = if text.trim().is_empty() {
            self.insert_block(&format!("{block}\n"), 2, 0);
            cur.line
        } else {
            let (_, tab) = self.ui.ed();
            tab.editor.set_cursor(Cursor::new(cur.line, text.len()));
            self.insert_block(&format!("\n{block}\n"), 3, 0);
            cur.line + 1
        };
        self.draw_enter(start);
        if let Some(d) = self.ui.draw_ed.as_mut().filter(|_| self.ui.draw_last.is_none()) {
            d.ed.tool = draw::Tool::Rect;
        }
        self.request_redraw();
    }

    /// Entra na edição do desenho cuja cerca está na linha `start`.
    fn draw_enter(&mut self, start: usize) {
        let (ti, pi) = (self.ui.active, self.ui.tab().cur);
        let Some(doc) = self.ui.tab().draws.iter().find(|d| d.start == start).map(|d| d.doc.clone()) else { return };
        let mut ed = draw::Editor::new(start, doc);
        if let Some((tool, style, lock)) = self.ui.draw_last {
            (ed.tool, ed.style, ed.lock) = (tool, style, lock);
        }
        self.ui.draw_ed = Some(DrawEdit { tab: ti, page: pi, ed });
        self.ui.slash = None;
        self.request_redraw();
    }

    /// Sai da edição (grava o texto em digitação).
    fn draw_exit(&mut self) {
        let Some(mut d) = self.ui.draw_ed.take() else { return };
        let (ti, pi) = (d.tab, d.page);
        self.ui.draw_last = Some((d.ed.tool, d.ed.style, d.ed.lock));
        let out = d.ed.finish_typing();
        if out.commit && ti == self.ui.active && pi == self.ui.tab().cur {
            self.ui.draw_ed = Some(d);
            self.draw_commit();
            self.ui.draw_ed = None;
        }
        let fp = self.ui.font_px();
        let Ui { font_system, images, tabs, .. } = &mut self.ui;
        if let Some(page) = tabs.get_mut(ti).and_then(|t| t.pages.get_mut(pi)) {
            if page.draw_live.take().is_some() {
                page.restyle(font_system, images, fp);
            }
        }
        self.set_cursor_icon(CursorIcon::Default);
        self.request_redraw();
    }

    /// Ponto da tela → unidades do desenho em edição.
    fn draw_units(&self, px: i32, py: i32) -> Option<(f32, f32)> {
        let d = self.ui.draw_ed.as_ref()?;
        let &(r, _, k) = self.ui.hits.draws.iter().find(|(_, l, _)| *l == d.ed.line)?;
        Some(((px - r.x) as f32 / k, (py - r.y) as f32 / k))
    }

    /// Resultado de um evento do editor: relayout se a altura mudou, gravação.
    fn draw_out(&mut self, out: draw::Out) {
        if let Some(d) = self.ui.draw_ed.as_ref() {
            let (line, h) = (d.ed.line, d.ed.doc.height);
            let fp = self.ui.font_px();
            let page_h = self.ui.tab().draws.iter().find(|b| b.start == line).map(|b| b.doc.height);
            let live = self.ui.tab().draw_live;
            if page_h != Some(h) && live != Some((line, h)) {
                let Ui { font_system, images, tabs, active, .. } = &mut self.ui;
                let tab = &mut tabs[*active];
                let cur = tab.cur;
                let page = &mut tab.pages[cur];
                page.draw_live = Some((line, h));
                page.restyle(font_system, images, fp);
            }
        }
        if out.commit {
            self.draw_commit();
        }
        if out.redraw || out.commit {
            self.request_redraw();
        }
    }

    /// Grava o desenho em edição na nota: troca o bloco inteiro numa única
    /// alteração (Ctrl+Z desfaz como qualquer edição).
    fn draw_commit(&mut self) {
        let Some(d) = self.ui.draw_ed.as_ref() else { return };
        let line = d.ed.line;
        let mut lines = vec![d.ed.doc.fence()];
        lines.extend(d.ed.doc.body());
        lines.push("```".to_string());
        let new = lines.join("\n");
        let Some(end) = self.ui.tab().draws.iter().find(|b| b.start == line).map(|b| b.end) else { return };
        let (_, tab) = self.ui.ed();
        let old_n = end - line + 1;
        let new_n = lines.len();
        let end_len = tab.line_text(end).len();
        let cur = tab.editor.cursor();
        let had_close = tab.lines.get(end).is_some_and(|l| l.block == Block::Fence);
        let new = if had_close { new } else { format!("{new}\n") };
        tab.editor.set_selection(Selection::None);
        tab.editor.start_change();
        tab.editor.delete_range(Cursor::new(line, 0), Cursor::new(end, end_len));
        tab.editor.insert_at(Cursor::new(line, 0), &new, None);
        let change = tab.editor.finish_change();
        // O cursor de texto fica onde estava (fora do bloco).
        let c = if cur.line > end { Cursor::new(cur.line + new_n - old_n.min(cur.line + new_n), cur.index) } else if cur.line >= line { Cursor::new(line + new_n, 0) } else { cur };
        let n = tab.editor.with_buffer(|b| b.lines.len());
        tab.editor.set_cursor(Cursor::new(c.line.min(n - 1), 0).max(Cursor::new(c.line.min(n - 1), c.index.min(tab.line_text(c.line.min(n - 1)).len()))));
        tab.draw_live = None;
        self.after_change(change, true);
    }

    /// Clique: no desenho em edição (barra, painel ou tela), num desenho
    /// (entra na edição) ou fora (sai). Devolve se o clique foi consumido.
    fn draw_press(&mut self, px: i32, py: i32, button: u32) -> bool {
        let hit = self.ui.hits.draws.iter().find(|(r, _, _)| r.contains(px, py)).map(|&(_, l, _)| l);
        if let Some(d) = self.ui.draw_ed.as_ref() {
            let line = d.ed.line;
            if let Some(&(_, b)) = self.ui.hits.draw_btns.iter().find(|(r, _)| r.contains(px, py)) {
                if button == BTN_LEFT {
                    self.draw_button(b);
                }
                return true;
            }
            if self.ui.hits.draw_panels.iter().any(|r| r.contains(px, py)) {
                return true;
            }
            if hit != Some(line) {
                self.draw_exit();
                if hit.is_none() {
                    return false;
                }
            }
        }
        let Some(line) = hit else { return false };
        if button != BTN_LEFT {
            return button == BTN_RIGHT;
        }
        if self.ui.draw_ed.is_none() {
            self.draw_enter(line);
        }
        let Some(p) = self.draw_units(px, py) else { return true };
        // Duplo clique (mesmo lugar, 400 ms).
        let now = Instant::now();
        let (t, pos, n) = self.draw_clicks;
        let clicks = if now.duration_since(t) < Duration::from_millis(400) && (pos.0 - px).abs() < 6 && (pos.1 - py).abs() < 6 { n + 1 } else { 1 };
        self.draw_clicks = (now, (px, py), clicks);
        let shift = self.modifiers.shift;
        let out = self.ui.draw_ed.as_mut().map(|d| d.ed.press(p, shift, clicks)).unwrap_or_default();
        self.draw_out(out);
        true
    }

    fn draw_motion(&mut self, px: i32, py: i32) -> bool {
        let Some(d) = self.ui.draw_ed.as_ref() else { return false };
        let line = d.ed.line;
        let over_ui = self.ui.hits.draw_panels.iter().any(|r| r.contains(px, py));
        let inside = self.ui.hits.draws.iter().any(|(r, l, _)| *l == line && r.contains(px, py));
        if !d.ed.dragging() && (!inside || over_ui) {
            if over_ui {
                self.ui.hover = (px, py);
                self.set_cursor_icon(CursorIcon::Pointer);
                self.request_redraw();
                return true;
            }
            return false;
        }
        self.ui.hover = (px, py);
        let Some(p) = self.draw_units(px, py) else { return false };
        let shift = self.modifiers.shift;
        let d = self.ui.draw_ed.as_mut().expect("em edição");
        let out = d.ed.motion(p, shift);
        let icon = match d.ed.tool {
            draw::Tool::Select => {
                let near_bottom = (p.1 - d.ed.doc.height).abs() <= 6.0;
                if near_bottom {
                    CursorIcon::NsResize
                } else if draw::topmost(&d.ed.doc, p).is_some() {
                    CursorIcon::Move
                } else {
                    CursorIcon::Default
                }
            }
            draw::Tool::Text => CursorIcon::Text,
            draw::Tool::Eraser => CursorIcon::Pointer,
            _ => CursorIcon::Crosshair,
        };
        self.set_cursor_icon(icon);
        // Durante o arraste só redesenha; grava ao soltar.
        self.draw_out(draw::Out { redraw: out.redraw, commit: false });
        if !out.redraw {
            self.request_redraw();
        }
        true
    }

    fn draw_button(&mut self, b: DrawBtn) {
        use draw::Style;
        let Some(d) = self.ui.draw_ed.as_mut() else { return };
        let ed = &mut d.ed;
        let out = match b {
            DrawBtn::Tool(t) => ed.set_tool(t),
            DrawBtn::Lock => {
                ed.lock = !ed.lock;
                draw::Out { redraw: true, commit: false }
            }
            DrawBtn::Done => {
                self.draw_exit();
                return;
            }
            DrawBtn::DeleteBlock => {
                self.draw_delete_block();
                return;
            }
            DrawBtn::Stroke(c) => ed.apply_style(|s: &mut Style| s.stroke = c),
            DrawBtn::Bg(c) => ed.apply_style(|s: &mut Style| s.bg = c),
            DrawBtn::Fill(f) => ed.apply_style(|s: &mut Style| s.fill = f),
            DrawBtn::Width(w) => ed.apply_style(|s: &mut Style| s.width = w),
            DrawBtn::Dash(v) => ed.apply_style(|s: &mut Style| s.dash = v),
            DrawBtn::Round(v) => ed.apply_style(|s: &mut Style| s.round = v),
            DrawBtn::Start(h) => ed.apply_style(|s: &mut Style| s.start = h),
            DrawBtn::End(h) => ed.apply_style(|s: &mut Style| s.end = h),
            DrawBtn::Font(f) => ed.apply_style(|s: &mut Style| s.font = f),
            DrawBtn::Opacity(o) => ed.apply_style(|s: &mut Style| s.opacity = o),
            DrawBtn::Front => ed.reorder(true, false),
            DrawBtn::Back => ed.reorder(false, false),
            DrawBtn::Dup => ed.duplicate(),
            DrawBtn::Del => ed.delete_selection(),
        };
        self.draw_out(out);
    }

    /// Apaga o bloco do desenho inteiro (desfazível).
    fn draw_delete_block(&mut self) {
        let Some(d) = self.ui.draw_ed.take() else { return };
        let line = d.ed.line;
        let Some(end) = self.ui.tab().draws.iter().find(|b| b.start == line).map(|b| b.end) else { return };
        let n = self.ui.tab().editor.with_buffer(|b| b.lines.len());
        let (_, tab) = self.ui.ed();
        tab.draw_live = None;
        tab.editor.set_selection(Selection::None);
        tab.editor.start_change();
        // Leva junto a quebra de linha (a de depois, ou a de antes no fim da nota).
        let (a, b) = if end + 1 < n { (Cursor::new(line, 0), Cursor::new(end + 1, 0)) } else if line > 0 {
            let prev = tab.line_text(line - 1).len();
            (Cursor::new(line - 1, prev), Cursor::new(end, tab.line_text(end).len()))
        } else {
            (Cursor::new(line, 0), Cursor::new(end, tab.line_text(end).len()))
        };
        tab.editor.delete_range(a, b);
        tab.editor.set_cursor(a);
        let change = tab.editor.finish_change();
        self.after_change(change, true);
        self.set_cursor_icon(CursorIcon::Default);
    }

    /// Teclas no desenho em edição. Devolve se a tecla foi usada.
    fn draw_key(&mut self, ev: &KeyEvent) -> bool {
        let m = self.modifiers;
        let sym = ev.keysym;
        let typing = self.ui.draw_ed.as_ref().is_some_and(|d| d.ed.typing.is_some());
        let ch = sym.key_char().map(|c| c.to_ascii_lowercase());
        // Desfazer/refazer: o da nota; o desenho é relido do texto.
        if m.ctrl && !typing && (ch == Some('z') || ch == Some('y')) {
            if ch == Some('y') || m.shift { self.redo() } else { self.undo() }
            self.draw_reload();
            return true;
        }
        let Some(d) = self.ui.draw_ed.as_mut() else { return false };
        let ed = &mut d.ed;
        if typing {
            use draw::CaretMove as C;
            let word = m.ctrl;
            let out = match sym {
                Keysym::Escape => ed.finish_typing(),
                Keysym::Return | Keysym::KP_Enter => ed.type_str("\n"),
                Keysym::BackSpace => ed.backspace(),
                Keysym::Delete | Keysym::KP_Delete => ed.delete_forward(),
                Keysym::Left => ed.move_caret(if word { C::WordLeft } else { C::Left }, m.shift),
                Keysym::Right => ed.move_caret(if word { C::WordRight } else { C::Right }, m.shift),
                Keysym::Up => ed.move_caret(C::Up, m.shift),
                Keysym::Down => ed.move_caret(C::Down, m.shift),
                Keysym::Home => ed.move_caret(C::Home, m.shift),
                Keysym::End => ed.move_caret(C::End, m.shift),
                _ if m.ctrl && ch == Some('a') => ed.select_all_text(),
                _ => match ev.utf8.as_ref().filter(|t| !t.is_empty() && !t.chars().any(char::is_control)) {
                    Some(t) if !m.ctrl && !m.alt => ed.type_str(&t.clone()),
                    _ => draw::Out::default(),
                },
            };
            self.draw_out(out);
            return true;
        }
        let step = if m.shift { 10.0 } else { 1.0 };
        let out = match (sym, ch) {
            (Keysym::Escape, _) => {
                let (handled, out) = ed.escape();
                if !handled {
                    self.draw_exit();
                    return true;
                }
                out
            }
            (Keysym::Delete | Keysym::BackSpace, _) => ed.delete_selection(),
            (Keysym::Left, _) => ed.nudge(-step, 0.0),
            (Keysym::Right, _) => ed.nudge(step, 0.0),
            (Keysym::Up, _) => ed.nudge(0.0, -step),
            (Keysym::Down, _) => ed.nudge(0.0, step),
            (Keysym::Return | Keysym::KP_Enter, _) if !m.ctrl => {
                // Enter numa forma/seta selecionada: edita o rótulo.
                match ed.sel[..] {
                    [id] if ed.doc.get(id).is_some_and(|e| e.kind != draw::Kind::Free) => {
                        ed.begin_typing(id);
                        draw::Out { redraw: true, commit: false }
                    }
                    _ => draw::Out::default(),
                }
            }
            (_, Some('d')) if m.ctrl => ed.duplicate(),
            (_, Some('a')) if m.ctrl => ed.select_all(),
            (_, Some(']')) if m.ctrl => ed.reorder(true, m.shift),
            (_, Some('[')) if m.ctrl => ed.reorder(false, m.shift),
            (_, Some('}')) if m.ctrl => ed.reorder(true, true),
            (_, Some('{')) if m.ctrl => ed.reorder(false, true),
            (_, Some('q')) if !m.ctrl && !m.alt => {
                ed.lock = !ed.lock;
                draw::Out { redraw: true, commit: false }
            }
            (_, Some(c)) if !m.ctrl && !m.alt => match draw::Tool::BAR.iter().find(|(_, _, l, n)| *l == c || *n == c) {
                Some(&(t, ..)) => ed.set_tool(t),
                // Outras letras não vão para o texto da nota.
                None => draw::Out::default(),
            },
            _ => return false,
        };
        self.draw_out(out);
        true
    }

    /// Relê o desenho em edição do texto (depois de desfazer/refazer).
    fn draw_reload(&mut self) {
        let Some(line) = self.ui.draw_ed.as_ref().map(|d| d.ed.line) else { return };
        // O cursor da nota não fica nas linhas escondidas do bloco.
        if let Some(end) = self.ui.tab().draws.iter().find(|b| b.start == line).map(|b| b.end) {
            let c = self.ui.tab().editor.cursor();
            if c.line >= line && c.line <= end {
                let n = self.ui.tab().editor.with_buffer(|b| b.lines.len());
                let (_, tab) = self.ui.ed();
                tab.editor.set_cursor(Cursor::new((end + 1).min(n - 1), 0));
            }
        }
        match self.ui.tab().draws.iter().find(|b| b.start == line).map(|b| b.doc.clone()) {
            Some(doc) => {
                if let Some(d) = self.ui.draw_ed.as_mut() {
                    d.ed.sel.retain(|id| doc.get(*id).is_some());
                    d.ed.typing = None;
                    d.ed.doc = doc;
                }
            }
            None => self.ui.draw_ed = None,
        }
        self.request_redraw();
    }

    // ---------- timers ----------

    fn wake_cursor(&mut self) {
        self.ui.cursor_visible = true;
        self.blink_until = Instant::now() + Duration::from_secs(BLINK_FOR_SECS);
        if self.blink_token.is_none() {
            let token = self
                .loop_handle
                .insert_source(Timer::from_duration(Duration::from_millis(BLINK_MS)), |_, _, app| {
                    if !app.ui.focused || Instant::now() > app.blink_until || app.ui.list_open {
                        app.ui.cursor_visible = true;
                        app.blink_token = None;
                        app.request_redraw();
                        return TimeoutAction::Drop;
                    }
                    app.ui.cursor_visible = !app.ui.cursor_visible;
                    app.request_redraw();
                    TimeoutAction::ToDuration(Duration::from_millis(BLINK_MS))
                })
                .ok();
            self.blink_token = token;
        }
    }

    fn schedule_autosave(&mut self) {
        if let Some(t) = self.autosave_token.take() {
            self.loop_handle.remove(t);
        }
        self.autosave_token = self
            .loop_handle
            .insert_source(Timer::from_duration(Duration::from_millis(AUTOSAVE_MS)), |_, _, app| {
                app.autosave_token = None;
                app.ui.save_all();
                app.request_redraw();
                TimeoutAction::Drop
            })
            .ok();
    }

    fn flush(&mut self) {
        if let Some(t) = self.autosave_token.take() {
            self.loop_handle.remove(t);
        }
        self.ui.save_all();
    }

    // ---------- agenda: timers de tarefas e avisos de eventos ----------

    /// (Re)arma o relógio da agenda agora (ao iniciar/pausar um timer).
    fn kick_agenda(&mut self) {
        if let Some(t) = self.agenda_token.take() {
            self.loop_handle.remove(t);
        }
        self.agenda_token = self
            .loop_handle
            .insert_source(Timer::from_duration(Duration::from_millis(50)), |_, _, app| {
                TimeoutAction::ToDuration(app.agenda_tick())
            })
            .ok();
    }

    /// Um passo do relógio: encerra timers vencidos ou marcados, puxa o
    /// próximo da fila e dá os avisos de eventos das notas abertas.
    fn agenda_tick(&mut self) -> Duration {
        let now = agenda::now();
        let mut ended: Vec<(usize, usize, usize, bool, u32)> = Vec::new();
        let mut running = false;
        for (ti, tab) in self.ui.tabs.iter().enumerate() {
            for (pi, page) in tab.pages.iter().enumerate() {
                for (li, info) in page.lines.iter().enumerate() {
                    let Some(t) = &info.timer else { continue };
                    let agenda::TState::Run(sod) = t.state else { continue };
                    let end = agenda::resolve_clock(sod, now);
                    if matches!(info.block, Block::Task(true)) {
                        let worked = (t.secs as i64 - (end - now)).clamp(0, t.secs as i64) as u32;
                        ended.push((ti, pi, li, true, worked));
                    } else if now >= end {
                        ended.push((ti, pi, li, false, t.secs));
                    } else {
                        running = true;
                    }
                }
            }
        }
        // De baixo para cima: inserir uma pausa não desloca os que faltam.
        for &(ti, pi, li, done, worked) in ended.iter().rev() {
            running |= self.timer_finish(ti, pi, li, done, worked);
        }
        self.event_alarms(now);
        if running {
            // Quadro inteiro só quando a pílula de algum timer cresce um pixel
            // (largura real da pílula na página atual; nas outras, 1 %).
            let mut steps = Vec::new();
            let cur = self.ui.tab().cur;
            for (pi, page) in self.ui.tab().pages.iter().enumerate() {
                for (li, info) in page.lines.iter().enumerate() {
                    if let Some(t) = &info.timer {
                        if let agenda::TState::Run(sod) = t.state {
                            let left = (agenda::resolve_clock(sod, now) - now).max(0);
                            let px = self.ui.hits.timers.iter().find(|(_, l)| pi == cur && *l == li).map_or(100, |(r, _)| r.w.max(1) as i64);
                            steps.push((pi, li, left * px / t.secs.max(1) as i64));
                        }
                    }
                }
            }
            let sig = cache_key(&steps);
            if sig != self.timer_sig {
                self.timer_sig = sig;
                self.request_redraw();
            } else {
                self.request_tick_redraw();
            }
        }
        Duration::from_secs(if running { 1 } else { 30 })
    }

    /// Avisos no PC dos eventos (`📅`) das notas abertas; o bot do Telegram
    /// faz o mesmo para todas as notas, e a marca em comum evita repetir.
    fn event_alarms(&mut self, now: i64) {
        // Só as linhas com evento (já analisadas); o texto só é lido na hora do aviso.
        let mut due = Vec::new();
        for tab in &self.ui.tabs {
            for page in &tab.pages {
                for (li, info) in page.lines.iter().enumerate() {
                    let Some(e) = &info.event else { continue };
                    if matches!(info.block, Block::Task(true)) {
                        continue;
                    }
                    for (kind, at) in [("antes", e.when - agenda::EARLY_SECS), ("hora", e.when)] {
                        if kind == "antes" && (!e.has_time || now >= e.when) {
                            continue;
                        }
                        if now >= at && now - at < agenda::GRACE_SECS {
                            due.push((kind, e.clone(), agenda::title_of_line(&page.line_text(li))));
                        }
                    }
                }
            }
        }
        for (kind, e, title) in due {
            if agenda::claim(&format!("pc:{kind}:{}:{title}", e.when)) {
                let head = if kind == "antes" { "📅 Daqui a 10 minutos" } else { "📅 Agora" };
                agenda::notify(head, &format!("{title} · {}", agenda::fmt_when(e.when, e.has_time)));
            }
        }
    }

    /// Troca o texto da linha `line` da página `pi` da aba `ti` (qualquer
    /// página, não só a em edição), com desfazer e cursor preservado.
    fn set_page_line(&mut self, ti: usize, pi: usize, line: usize, new: &str) {
        let fp = self.ui.font_px();
        let Ui { font_system, images, tabs, .. } = &mut self.ui;
        let page = &mut tabs[ti].pages[pi];
        let old = page.line_text(line);
        if old == new {
            return;
        }
        let cur = page.editor.cursor();
        page.editor.start_change();
        Self::replace_line(page, line, new);
        let change = page.editor.finish_change();
        if cur.line == line {
            let mut i = if cur.index >= old.len() { new.len() } else { cur.index.min(new.len()) };
            while !new.is_char_boundary(i) {
                i -= 1;
            }
            page.editor.set_selection(Selection::None);
            page.editor.set_cursor(Cursor::new(line, i));
        } else {
            page.editor.set_cursor(cur);
        }
        if let Some(ch) = change.filter(|c| !c.items.is_empty()) {
            page.touch_lines(&ch);
            page.undo.record(ch, true);
        }
        page.counts = None;
        page.restyle(font_system, images, fp);
        tabs[ti].on_text_changed();
        self.schedule_autosave();
        self.request_redraw();
    }

    /// Insere uma linha nova antes de `line` na página `pi` da aba `ti`.
    fn insert_page_line(&mut self, ti: usize, pi: usize, line: usize, text: &str) {
        let fp = self.ui.font_px();
        let Ui { font_system, images, tabs, .. } = &mut self.ui;
        let page = &mut tabs[ti].pages[pi];
        let cur = page.editor.cursor();
        page.editor.start_change();
        page.editor.insert_at(Cursor::new(line, 0), &format!("{text}\n"), None);
        let change = page.editor.finish_change();
        page.editor.set_cursor(if cur.line >= line { Cursor::new(cur.line + 1, cur.index) } else { cur });
        if let Some(ch) = change.filter(|c| !c.items.is_empty()) {
            page.touch_lines(&ch);
            page.undo.record(ch, true);
        }
        page.counts = None;
        page.restyle(font_system, images, fp);
        tabs[ti].on_text_changed();
        self.schedule_autosave();
        self.request_redraw();
    }

    fn timer_at(&self, ti: usize, pi: usize, line: usize) -> Option<(String, agenda::TimerMark)> {
        let page = self.ui.tabs.get(ti)?.pages.get(pi)?;
        page.lines.get(line).filter(|l| matches!(l.block, Block::Task(_)))?;
        let text = page.line_text(line);
        let t = agenda::parse_timer(&text)?;
        Some((text, t))
    }

    fn timer_set(&mut self, ti: usize, pi: usize, line: usize, state: agenda::TState, warn: bool) {
        if let Some((text, t)) = self.timer_at(ti, pi, line) {
            let new = agenda::with_state(&text, &t, state, warn);
            self.set_page_line(ti, pi, line, &new);
        }
    }

    fn timer_start(&mut self, ti: usize, pi: usize, line: usize, secs: u32) {
        let end = agenda::sec_of_day(agenda::now() + secs as i64);
        self.timer_set(ti, pi, line, agenda::TState::Run(end), false);
    }

    /// Clique no `⏱`: inicia (pausando outro que esteja rodando na nota),
    /// pausa ou retoma.
    fn timer_click(&mut self, ti: usize, pi: usize, line: usize) {
        let Some((_, t)) = self.timer_at(ti, pi, line) else { return };
        if self.ui.tabs[ti].pages[pi].lines.get(line).is_some_and(|l| matches!(l.block, Block::Task(true))) {
            return;
        }
        let now = agenda::now();
        match t.state {
            agenda::TState::Idle => {
                for p in 0..self.ui.tabs[ti].pages.len() {
                    for l in 0..self.ui.tabs[ti].pages[p].lines.len() {
                        if let Some((_, o)) = self.timer_at(ti, p, l) {
                            if let agenda::TState::Run(sod) = o.state {
                                let left = (agenda::resolve_clock(sod, now) - now).max(1) as u32;
                                self.timer_set(ti, p, l, agenda::TState::Pause(left), o.warn);
                            }
                        }
                    }
                }
                self.timer_start(ti, pi, line, t.secs);
                self.ui.tabs[ti].status = format!("⏱ {} iniciado", agenda::fmt_duration(t.secs));
            }
            agenda::TState::Run(sod) => {
                let left = (agenda::resolve_clock(sod, now) - now).max(1) as u32;
                self.timer_set(ti, pi, line, agenda::TState::Pause(left), t.warn);
                self.ui.tabs[ti].status = "⏱ pausado".to_string();
            }
            agenda::TState::Pause(left) => {
                self.timer_start(ti, pi, line, left);
                self.ui.tabs[ti].status = "⏱ retomado".to_string();
            }
        }
        self.kick_agenda();
    }

    /// Próximo timer parado da nota depois de (pi, line), de cima para baixo.
    fn next_timer(&self, ti: usize, pi: usize, line: usize) -> Option<(usize, usize)> {
        let tab = &self.ui.tabs[ti];
        for p in pi..tab.pages.len() {
            let from = if p == pi { line + 1 } else { 0 };
            for (l, info) in tab.pages[p].lines.iter().enumerate().skip(from) {
                if let (Block::Task(false), Some(t)) = (info.block, &info.timer) {
                    if t.state == agenda::TState::Idle && !t.warn {
                        return Some((p, l));
                    }
                }
            }
        }
        None
    }

    /// Fim de um timer: marcado a tempo (`done`) ou esgotado (⚠️ e aviso).
    /// Puxa o próximo da fila, com uma pausa a cada hora de trabalho.
    /// Devolve se algum timer ficou rodando.
    fn timer_finish(&mut self, ti: usize, pi: usize, line: usize, done: bool, worked: u32) -> bool {
        let Some((text, t)) = self.timer_at(ti, pi, line) else { return false };
        let title = agenda::title_of_line(&text);
        let rest = agenda::is_rest(&text);
        let end = agenda::deadline(&t, agenda::now()).unwrap_or(0);
        self.timer_set(ti, pi, line, agenda::TState::Idle, !done);
        {
            let tab = &mut self.ui.tabs[ti];
            tab.timer_work = if rest { 0 } else { tab.timer_work + worked };
        }
        let mut next = self.next_timer(ti, pi, line);
        if let Some((np, nl)) = next {
            let next_text = self.ui.tabs[ti].pages[np].line_text(nl);
            if !rest && !agenda::is_rest(&next_text) && self.ui.tabs[ti].timer_work >= agenda::WORK_BEFORE_REST {
                let indent = &next_text[..next_text.len() - next_text.trim_start().len()];
                let pause = format!("{indent}- [ ] {} {} {}", agenda::REST_TASK, agenda::TIMER, agenda::fmt_duration(agenda::REST_SECS));
                self.insert_page_line(ti, np, nl, &pause);
                self.ui.tabs[ti].timer_work = 0;
            }
            let secs = self.timer_at(ti, np, nl).map_or(0, |(_, t)| t.secs);
            if secs > 0 {
                self.timer_start(ti, np, nl, secs);
            } else {
                next = None;
            }
        }
        let next_title = next.map(|(np, nl)| agenda::title_of_line(&self.ui.tabs[ti].pages[np].line_text(nl)));
        let status = match (&next_title, done) {
            (Some(n), _) => format!("⏱ agora: {n}"),
            (None, true) => "⏱ fila concluída".to_string(),
            (None, false) => format!("⚠️ tempo esgotado: {title}"),
        };
        self.ui.tabs[ti].status = status;
        if !done && agenda::claim(&format!("pc:timer:{end}:{title}")) {
            let body = match &next_title {
                Some(n) => format!("{title}\nAgora: {n}"),
                None => title.clone(),
            };
            agenda::notify("⏱ Tempo esgotado", &body);
        } else if done && rest {
            // fim da pausa marcado à mão: nada a avisar
        }
        next.is_some()
    }

    /// `/timer`: transforma a linha em tarefa com `⏱ 25m` (duração selecionada
    /// para trocar digitando). Se já tem timer, só seleciona a duração.
    fn add_timer(&mut self) {
        let line = self.ui.tab().editor.cursor().line;
        if !matches!(self.ui.tab().lines.get(line).map(|l| l.block), Some(Block::Task(_))) {
            self.set_prefix(Some(md::Prefix::Task));
        }
        let text = self.ui.tab().line_text(line);
        let (s, e) = match agenda::parse_timer(&text) {
            Some(t) => {
                let s = t.dur_end - text[..t.dur_end].bytes().rev().take_while(|b| b.is_ascii_alphanumeric()).count();
                (s, t.dur_end)
            }
            None => {
                // Tarefa ainda sem nome: o cursor fica antes do timer, para digitar o nome.
                let empty = { let (ind, n, _) = md::line_prefix(&text); ind + n >= text.trim_end().len() };
                let lead = if text.is_empty() || text.ends_with(' ') { "" } else { " " };
                let ins = format!("{lead}{}{} 25m", if empty { " " } else { "" }, agenda::TIMER);
                let (_, tab) = self.ui.ed();
                tab.editor.start_change();
                tab.editor.insert_at(Cursor::new(line, text.len()), &ins, None);
                let change = tab.editor.finish_change();
                self.after_change(change, true);
                if empty {
                    let (_, tab) = self.ui.ed();
                    tab.editor.set_selection(Selection::None);
                    tab.editor.set_cursor(Cursor::new(line, text.len() + lead.len()));
                    self.request_redraw();
                    return;
                }
                let e = text.len() + ins.len();
                (e - 3, e)
            }
        };
        let (_, tab) = self.ui.ed();
        tab.editor.set_selection(Selection::Normal(Cursor::new(line, s)));
        tab.editor.set_cursor(Cursor::new(line, e));
        self.request_redraw();
    }

    /// `/evento`: acrescenta `📅 dd/mm 09:00` (amanhã) com a data selecionada.
    fn add_event(&mut self) {
        let line = self.ui.tab().editor.cursor().line;
        let text = self.ui.tab().line_text(line);
        if let Some(e) = agenda::parse_event(&text, agenda::now()) {
            let s = e.at + agenda::EVENT.len() + 1;
            let (_, tab) = self.ui.ed();
            tab.editor.set_selection(Selection::Normal(Cursor::new(line, s.min(e.end))));
            tab.editor.set_cursor(Cursor::new(line, e.end));
            self.request_redraw();
            return;
        }
        let when = agenda::fmt_when(agenda::now() + 86_400, false);
        let date = when.split(' ').nth(1).unwrap_or("01/01").to_string();
        let empty = { let (ind, n, _) = md::line_prefix(&text); ind + n >= text.trim_end().len() };
        let lead = if text.is_empty() || text.ends_with(' ') { "" } else { " " };
        let ins = format!("{lead}{}{} {date} 09:00", if empty { " " } else { "" }, agenda::EVENT);
        let (_, tab) = self.ui.ed();
        tab.editor.start_change();
        tab.editor.insert_at(Cursor::new(line, text.len()), &ins, None);
        let change = tab.editor.finish_change();
        self.after_change(change, true);
        if empty {
            // Evento ainda sem nome: o cursor fica antes da data.
            let (_, tab) = self.ui.ed();
            tab.editor.set_selection(Selection::None);
            tab.editor.set_cursor(Cursor::new(line, text.len() + lead.len()));
            self.request_redraw();
            return;
        }
        let e = text.len() + ins.len();
        let (_, tab) = self.ui.ed();
        tab.editor.set_selection(Selection::Normal(Cursor::new(line, e - "dd/mm 09:00".len())));
        tab.editor.set_cursor(Cursor::new(line, e));
        self.request_redraw();
    }

    /// Ação "Iniciar/pausar timer" (menu): na linha do cursor.
    fn timer_toggle_here(&mut self) {
        let (ti, pi) = (self.ui.active, self.ui.tab().cur);
        let line = self.ui.tab().editor.cursor().line;
        if self.timer_at(ti, pi, line).is_none() {
            self.add_timer();
        } else {
            self.timer_click(ti, pi, line);
        }
    }

    // ---------- edição ----------

    fn edit(&mut self, action: Action, boundary: bool) {
        let (fs, tab) = self.ui.ed();
        tab.editor.start_change();
        tab.editor.action(fs, action);
        let change = tab.editor.finish_change();
        self.after_change(change, boundary);
    }

    fn after_change(&mut self, change: Option<Change>, boundary: bool) {
        let mut changed = false;
        if let Some(ch) = change {
            if !ch.items.is_empty() {
                self.ui.tab_mut().touch_lines(&ch);
                self.ui.tab_mut().undo.record(ch, boundary);
                changed = true;
            }
        }
        if changed {
            self.ui.tab_mut().reveal = true;
            let t0 = Instant::now();
            self.ui.restyle_active();
            let line = self.ui.tab().editor.cursor().line;
            if self.ui.format_tables(Some(line)) {
                self.ui.restyle_active();
            }
            prof_add(&mut self.ui.prof, P_RESTYLE, t0);
            let t0 = Instant::now();
            self.ui.tab_mut().last_line = line;
            self.ui.tab_mut().on_text_changed();
            self.schedule_autosave();
            prof_add(&mut self.ui.prof, P_DERIVED, t0);
        }
        self.wake_cursor();
        self.request_redraw();
    }

    /// Reformata o que ficou pendente depois de cada ação: assim a próxima
    /// ação (mesmo antes de um redesenho) vê layout e rolagem atualizados.
    fn settle(&mut self) {
        let t0 = Instant::now();
        let (fs, tab) = self.ui.ed();
        tab.editor.shape_as_needed(fs, true);
        prof_add(&mut self.ui.prof, P_SETTLE, t0);
    }

    /// Ao mudar de linha: alinha a tabela que o cursor acabou de deixar e
    /// reaplica os estilos (marcadores só aparecem na linha em edição).
    fn after_input(&mut self) {
        let line = self.ui.tab().editor.cursor().line;
        if line != self.ui.tab().last_line {
            self.ui.tab_mut().last_line = line;
            if self.ui.format_tables(Some(line)) {
                self.ui.tab_mut().on_text_changed();
                self.schedule_autosave();
            }
            self.ui.restyle_active();
            self.request_redraw();
        }
        self.settle();
    }

    fn insert_text(&mut self, text: &str) {
        if text.is_empty() {
            return;
        }
        if let Some(d) = self.ui.draw_ed.as_mut().filter(|d| d.ed.typing.is_some()) {
            let out = d.ed.type_str(text);
            self.draw_out(out);
            return;
        }
        self.ensure_fonts(text);
        self.leave_structural();
        let text = text.replace("\r\n", "\n").replace('\r', "\n");
        let boundary = text.chars().last().is_some_and(char::is_whitespace) || text.chars().count() > 1;
        let (_, tab) = self.ui.ed();
        tab.editor.start_change();
        tab.editor.insert_string(&text, None);
        let change = tab.editor.finish_change();
        self.after_change(change, boundary);
    }

    fn motion(&mut self, m: Motion, shift: bool) {
        let (_, tab) = self.ui.ed();
        if shift {
            if tab.editor.selection() == Selection::None {
                tab.editor.set_selection(Selection::Normal(tab.editor.cursor()));
            }
        } else {
            tab.editor.set_selection(Selection::None);
        }
        let before = tab.editor.cursor();
        if matches!(m, Motion::Left | Motion::Right | Motion::LeftWord | Motion::RightWord)
            && self.column_grid_move(matches!(m, Motion::Right | Motion::RightWord))
        {
            if shift {
                self.update_primary();
            }
            self.wake_cursor();
            self.request_redraw();
            return;
        }
        if matches!(m, Motion::Up | Motion::Down) && self.row_vertical(m == Motion::Down, before) {
            if shift {
                self.update_primary();
            }
            self.wake_cursor();
            self.request_redraw();
            return;
        }
        let before_x = self.ui.tab().caret_xy(before).map(|c| c.0);
        let (fs, tab) = self.ui.ed();
        // Home alterna entre o primeiro caractere não-branco e a coluna 0.
        let m = if m == Motion::Home {
            let text = tab.line_text(before.line);
            let first = text.len() - text.trim_start().len();
            if before.index == first && first > 0 { Motion::Home } else { Motion::SoftHome }
        } else {
            m
        };
        tab.editor.action(fs, Action::Motion(m));
        // ↑ na primeira linha vai ao início do texto; ↓ na última, ao fim.
        if tab.editor.cursor() == before {
            match m {
                Motion::Up => tab.editor.set_cursor(Cursor::new(0, 0)),
                Motion::Down => {
                    let end = tab.end_cursor();
                    tab.editor.set_cursor(end);
                }
                _ => {}
            }
        }
        // Entrando ou saindo de uma faixa de imagem na vertical: a coluna (x)
        // vem da posição visual, não dos glifos invisíveis da linha crua.
        let now = tab.editor.cursor();
        if matches!(m, Motion::Up | Motion::Down) && now.line != before.line {
            let rows = |l: usize| self.ui.tab().img_rows.iter().any(|r| r.line == l);
            if let (true, Some(x)) = (rows(before.line) || rows(now.line), before_x) {
                self.place_at_x(now.line, x, m == Motion::Down);
            }
        }
        let tab = self.ui.tab();
        let horizontal = !matches!(m, Motion::Up | Motion::Down | Motion::PageUp | Motion::PageDown | Motion::Vertical(_));
        let forward = match m {
            Motion::BufferStart => true,
            Motion::BufferEnd => false,
            _ => tab.editor.cursor() > before,
        };
        self.settle_cursor(before, forward, horizontal);
        let forward = self.ui.tab().editor.cursor() > before || (forward && !horizontal);
        self.snap_out_of_image(forward);
        if shift {
            self.update_primary();
        }
        self.wake_cursor();
        self.request_redraw();
    }

    /// Depois de mover o cursor: se ele parou numa linha estrutural (`:::`,
    /// `|||`, separador de tabela) ou dobrada, leva-o à linha editável vizinha.
    /// Num bloco de colunas as setas andam em grade: → no fim de uma coluna vai
    /// à próxima, ← no início volta à anterior, ↑/↓ saem do bloco por cima ou
    /// por baixo; vindo de fora, ↓/→ entram na primeira coluna. `before` é a
    /// posição anterior ao movimento (restaurada se não houver para onde ir).
    fn settle_cursor(&mut self, before: Cursor, forward: bool, horizontal: bool) {
        for _ in 0..64 {
            let tab = self.ui.tab();
            let c = tab.editor.cursor();
            if !tab.lines.get(c.line).is_some_and(|l| l.skip_cursor()) {
                return;
            }
            let n = tab.lines.len();
            let after = |l: usize| (l + 1 < n).then(|| Cursor::new(l + 1, 0));
            let above = |l: usize| (l > 0).then(|| Cursor::new(l - 1, tab.line_text(l - 1).len()));
            let mut heal: Option<(usize, usize)> = None;
            let target = match tab.col_block_of(c.line) {
                Some(bi) => {
                    let b = &tab.columns[bi];
                    let entry = |ci: usize, at_start: bool| -> Option<Cursor> {
                        let col = &b.cols[ci];
                        if col.map.is_empty() {
                            return None;
                        }
                        Some(if at_start { Cursor::new(col.first, 0) } else { Cursor::new(col.last, tab.line_text(col.last).len()) })
                    };
                    let from = tab.column_of(before.line).filter(|&(fb, _)| fb == bi).map(|(_, ci)| ci);
                    let last = b.cols.len() - 1;
                    let (ci, at_start, exit) = match (from, forward, horizontal) {
                        // De dentro do bloco só se chega aqui por ↑/↓ (← e → andam
                        // em grade em `column_grid_move`): sai por baixo ou por cima.
                        (Some(_), true, _) => (0, true, Some(after(b.end))),
                        (Some(_), false, _) => (0, true, Some(above(b.start))),
                        (None, true, _) => (0, true, None),
                        (None, false, true) => (last, false, None),
                        (None, false, false) => (0, false, None),
                    };
                    match exit {
                        Some(t) => t,
                        None => match entry(ci, at_start) {
                            Some(t) => Some(t),
                            None => {
                                heal = Some((bi, ci));
                                None
                            }
                        },
                    }
                }
                None => if forward { after(c.line) } else { above(c.line) },
            };
            if let Some((bi, ci)) = heal {
                self.create_col_line(bi, ci);
                return;
            }
            let target = target.or_else(|| if forward { above(c.line) } else { after(c.line) });
            let (_, tab) = self.ui.ed();
            match target {
                Some(t) if t != c => tab.editor.set_cursor(t),
                _ => {
                    tab.editor.set_cursor(before);
                    return;
                }
            }
        }
    }

    /// Cria uma linha vazia no fim da coluna `ci` (ou logo após o seu separador,
    /// se ela não tiver nenhuma) e põe o cursor nela.
    fn create_col_line(&mut self, bi: usize, ci: usize) {
        let tab = self.ui.tab();
        let Some(b) = tab.columns.get(bi) else { return };
        let at = match b.cols.get(ci).filter(|c| !c.map.is_empty()) {
            Some(c) => Cursor::new(c.last, tab.line_text(c.last).len()),
            None => match tab.col_sep_line(bi, ci) {
                Some(sep) => Cursor::new(sep, tab.line_text(sep).len()),
                None => return,
            },
        };
        let (_, tab) = self.ui.ed();
        tab.editor.set_selection(Selection::None);
        tab.editor.start_change();
        tab.editor.insert_at(at, "\n", None);
        let change = tab.editor.finish_change();
        tab.editor.set_cursor(Cursor::new(at.line + 1, 0));
        self.after_change(change, true);
    }

    /// ← / → nas bordas de uma célula de colunas andam em grade, como numa
    /// tabela: → no fim da linha `r` da coluna `ci` vai à linha `r` da coluna
    /// seguinte (criando-a se não existir); no fim da última coluna vai à linha
    /// `r+1` da coluna 1. ← faz o inverso; na primeira célula sai do bloco por
    /// cima. Devolve `false` se o cursor não está numa borda de célula.
    fn column_grid_move(&mut self, right: bool) -> bool {
        let tab = self.ui.tab();
        let c = tab.editor.cursor();
        let Some((bi, ci)) = tab.column_of(c.line) else { return false };
        let len = tab.line_text(c.line).len();
        if (right && c.index < len) || (!right && c.index > 0) {
            return false;
        }
        let b = &tab.columns[bi];
        let last = b.cols.len() - 1;
        let r = b.cols[ci].map.iter().position(|&m| m == c.line).unwrap_or(0);
        let end_of = |l: usize| Cursor::new(l, tab.line_text(l).len());
        let target: Result<Cursor, usize> = if right {
            let (tci, tr) = if ci < last { (ci + 1, r) } else { (0, r + 1) };
            b.cols[tci].map.get(tr).map(|&l| Cursor::new(l, 0)).ok_or(tci)
        } else if ci > 0 {
            let m = &b.cols[ci - 1].map;
            m.get(r).or(m.last()).map(|&l| end_of(l)).ok_or(ci - 1)
        } else if r > 0 {
            let m = &b.cols[last].map;
            m.get(r - 1).or(m.last()).map(|&l| end_of(l)).ok_or(last)
        } else {
            match (b.start > 0).then(|| end_of(b.start - 1)) {
                Some(t) => Ok(t),
                None => return true,
            }
        };
        match target {
            Ok(t) => {
                let (_, tab) = self.ui.ed();
                tab.editor.set_cursor(t);
                self.settle_cursor(c, !right, true);
            }
            Err(tci) => self.create_col_line(bi, tci),
        }
        true
    }

    /// Antes de editar: um cursor parado numa linha estrutural vai para a
    /// próxima linha editável, para nunca corromper `:::`, `|||` ou `|---|`.
    fn leave_structural(&mut self) {
        let tab = self.ui.tab();
        let c = tab.editor.cursor();
        if tab.lines.get(c.line).is_some_and(|l| l.skip_cursor()) {
            self.settle_cursor(c, true, false);
        }
    }

    fn delete_word(&mut self, backward: bool) {
        let (fs, tab) = self.ui.ed();
        if tab.editor.selection() == Selection::None {
            tab.editor.set_selection(Selection::Normal(tab.editor.cursor()));
            let m = if backward { Motion::PreviousWord } else { Motion::NextWord };
            tab.editor.action(fs, Action::Motion(m));
        }
        tab.editor.start_change();
        tab.editor.delete_selection();
        let change = tab.editor.finish_change();
        self.after_change(change, true);
    }

    fn select_all(&mut self) {
        let tab = self.ui.tab_mut();
        let end = tab.end_cursor();
        tab.editor.set_selection(Selection::Normal(Cursor::new(0, 0)));
        tab.editor.set_cursor(end);
        self.update_primary();
        self.request_redraw();
    }

    fn undo(&mut self) {
        let change = self.ui.tab_mut().undo.undo();
        self.apply(change);
    }

    fn redo(&mut self) {
        let change = self.ui.tab_mut().undo.redo();
        self.apply(change);
    }

    fn apply(&mut self, change: Option<Change>) {
        let Some(change) = change else { return };
        {
            let tab = self.ui.tab_mut();
            tab.editor.set_selection(Selection::None);
            tab.editor.apply_change(&change);
            tab.touch_lines(&change);
        }
        self.ui.restyle_active();
        let tab = self.ui.tab_mut();
        tab.last_line = tab.editor.cursor().line;
        tab.on_text_changed();
        self.schedule_autosave();
        self.wake_cursor();
        self.request_redraw();
        self.settle();
    }

    /// Enter: continua listas, encerra item vazio, adiciona linha em tabela.
    /// Shift+Enter: quebra curta. Põe `\` no fim do trecho (quebra dura do
    /// CommonMark) e faz a quebra normal (continua listas e toggles): a linha
    /// seguinte fica 0.25 em mais perto que numa quebra comum. Vale para
    /// texto, listas, títulos, citações e `---`; em tabela vira nova linha.
    fn soft_enter(&mut self) {
        let tab = self.ui.tab();
        let cur = tab.editor.cursor();
        let block = tab.lines.get(cur.line).map(|l| l.block);
        if matches!(block, Some(Block::Table | Block::TableSep)) {
            self.smart_enter();
            return;
        }
        if matches!(block, Some(Block::ColStart | Block::ColSep | Block::ColEnd | Block::Fence | Block::Code | Block::Image | Block::Space)) {
            self.edit(Action::Enter, true);
            return;
        }
        let before = tab.line_text(cur.line);
        let head = &before[..cur.index.min(before.len())];
        if !head.trim_end().ends_with('\\') {
            self.insert_text("\\");
        }
        self.smart_enter();
    }

    fn is_space_line(&self, i: usize) -> bool {
        self.ui.tab().lines.get(i).is_some_and(|l| l.block == Block::Space)
    }

    /// Apaga as linhas `a..=b` inteiras; o cursor fica no início do que as seguia.
    fn delete_lines(&mut self, a: usize, b: usize) {
        let n = self.ui.tab().lines.len();
        let (start, end, at) = if b + 1 < n {
            (Cursor::new(a, 0), Cursor::new(b + 1, 0), Cursor::new(a, 0))
        } else if a > 0 {
            let prev_len = self.ui.tab().line_text(a - 1).len();
            (Cursor::new(a - 1, prev_len), Cursor::new(b, self.ui.tab().line_text(b).len()), Cursor::new(a - 1, prev_len))
        } else {
            (Cursor::new(0, 0), Cursor::new(b, self.ui.tab().line_text(b).len()), Cursor::new(0, 0))
        };
        let (_, tab) = self.ui.ed();
        tab.editor.set_selection(Selection::None);
        tab.editor.start_change();
        tab.editor.delete_range(start, end);
        let change = tab.editor.finish_change();
        tab.editor.set_cursor(at);
        self.after_change(change, true);
    }

    /// Põe o cursor em `to` e, se for linha estrutural, acomoda-o como uma seta faria.
    fn settle_after_move(&mut self, to: Cursor, before: Cursor, forward: bool, horizontal: bool) {
        let (_, tab) = self.ui.ed();
        tab.editor.set_selection(Selection::None);
        tab.editor.set_cursor(to);
        self.settle_cursor(before, forward, horizontal);
        self.wake_cursor();
        self.request_redraw();
    }

    /// Apaga a linha `i` inteira (com a quebra que a segue, ou a anterior se for a última).
    fn delete_whole_line(&mut self, i: usize) {
        let n = self.ui.tab().lines.len();
        let (start, end) = if i + 1 < n {
            (Cursor::new(i, 0), Cursor::new(i + 1, 0))
        } else if i > 0 {
            let prev_len = self.ui.tab().line_text(i - 1).len();
            (Cursor::new(i - 1, prev_len), Cursor::new(i, self.ui.tab().line_text(i).len()))
        } else {
            (Cursor::new(0, 0), Cursor::new(0, self.ui.tab().line_text(0).len()))
        };
        let (_, tab) = self.ui.ed();
        tab.editor.set_selection(Selection::None);
        tab.editor.start_change();
        tab.editor.delete_range(start, end);
        let change = tab.editor.finish_change();
        tab.editor.set_cursor(start);
        self.after_change(change, true);
    }

    /// Backspace: um meio espaço some inteiro (na linha dele ou no início da linha seguinte).
    fn smart_backspace(&mut self) {
        let tab = self.ui.tab();
        let cur = tab.editor.cursor();
        if tab.editor.selection() == Selection::None && tab.pages.len() > 1 && tab.page_text().is_empty() {
            // Página vazia: Backspace a remove e volta para a anterior.
            self.delete_page();
            return;
        }
        if tab.editor.selection() == Selection::None {
            // Logo depois de uma imagem: ela some inteira.
            if let Some(im) = tab.inline_imgs.iter().find(|im| im.line == cur.line && im.end == cur.index) {
                let (start, end) = (im.start, im.end);
                self.delete_image(cur.line, start, end);
                return;
            }
            if self.is_space_line(cur.line) {
                self.delete_whole_line(cur.line);
                return;
            }
            if cur.index == 0 && cur.line > 0 && self.is_space_line(cur.line - 1) {
                self.delete_whole_line(cur.line - 1);
                let (_, tab) = self.ui.ed();
                tab.editor.set_cursor(Cursor::new(cur.line - 1, 0));
                return;
            }
            // No início de uma linha após `:::`/`|||`/`|---|`: nunca funde com a
            // linha estrutural. Bloco de colunas vazio some inteiro; senão o
            // cursor só anda para a célula anterior.
            if cur.index == 0 && cur.line > 0 && tab.lines.get(cur.line - 1).is_some_and(|l| l.skip_cursor() && !l.folded) {
                if let Some(bi) = tab.col_block_of(cur.line - 1).filter(|&bi| tab.col_block_empty(bi)) {
                    let (start, end) = (tab.columns[bi].start, tab.columns[bi].end);
                    self.delete_lines(start, end);
                    return;
                }
                if tab.column_of(cur.line).is_some() {
                    self.column_grid_move(false);
                } else {
                    self.settle_after_move(Cursor::new(cur.line - 1, 0), cur, false, true);
                }
                self.wake_cursor();
                self.request_redraw();
                return;
            }
        }
        self.edit(Action::Backspace, false);
    }

    /// Delete: no fim de uma linha seguida de meio espaço, apaga o meio espaço.
    fn smart_delete(&mut self) {
        let tab = self.ui.tab();
        let cur = tab.editor.cursor();
        if tab.editor.selection() == Selection::None {
            // Logo antes de uma imagem: ela some inteira.
            if let Some(im) = tab.inline_imgs.iter().find(|im| im.line == cur.line && im.start == cur.index) {
                let (start, end) = (im.start, im.end);
                self.delete_image(cur.line, start, end);
                return;
            }
            if self.is_space_line(cur.line) {
                self.delete_whole_line(cur.line);
                return;
            }
            let len = tab.line_text(cur.line).len();
            if cur.index >= len && self.is_space_line(cur.line + 1) {
                self.delete_whole_line(cur.line + 1);
                let (_, tab) = self.ui.ed();
                tab.editor.set_cursor(cur);
                return;
            }
            // No fim de uma linha antes de `|||`/`:::`/`|---|`: não funde.
            if cur.index >= len && tab.lines.get(cur.line + 1).is_some_and(|l| l.skip_cursor() && !l.folded) {
                return;
            }
        }
        self.edit(Action::Delete, false);
    }

    /// Ctrl+Shift+N: cópia da nota atual numa aba nova (vira um arquivo novo ao salvar).
    fn duplicate_note(&mut self) {
        let text = self.ui.tab().text();
        if text.trim().is_empty() {
            return;
        }
        self.flush();
        let bg = self.ui.tab().bg;
        let ems: Vec<Option<f32>> = self.ui.tab().pages.iter().map(|p| p.em).collect();
        let i = self.ui.new_tab();
        self.ui.active = i;
        let fp = self.ui.font_px();
        let Ui { font_system, images, tabs, .. } = &mut self.ui;
        tabs[i].bg = bg;
        tabs[i].load(&text, font_system, images, fp);
        for (pg, e) in tabs[i].pages.iter_mut().zip(ems) {
            pg.em = e;
        }
        tabs[i].saved_text.clear();
        tabs[i].status = "cópia (não salva)".to_string();
        tabs[i].on_text_changed();
        self.schedule_autosave();
        self.ui.persist_state();
        self.wake_cursor();
        self.request_redraw();
    }

    // ---------- seletor de emoji / símbolos ----------

    fn open_glyphs(&mut self, kind: GlyphKind) {
        self.ui.slash = None;
        self.ui.glyphs = Some(Glyphs::new(kind));
        self.request_redraw();
    }

    fn close_glyphs(&mut self) {
        self.ui.glyphs = None;
        // Os emoji do seletor (rótulos grandes e bitmaps coloridos) saem da memória.
        self.ui.labels.retain(|(k, _)| k.size != 22f32.to_bits() && k.size != 20f32.to_bits());
        self.ui.trim_memory(true);
        self.wake_cursor();
        self.request_redraw();
    }

    fn glyph_insert(&mut self, fi: usize) {
        let text = self.ui.glyphs.as_ref().and_then(|g| g.filtered.get(fi).map(|&i| glyphs(g.kind)[i].text));
        if let Some(t) = text {
            self.insert_text(t);
        }
        self.close_glyphs();
        self.after_input();
    }

    fn glyph_key(&mut self, sym: Keysym, ch: Option<char>, m: &Modifiers) {
        let Some(g) = self.ui.glyphs.as_mut() else { return };
        match sym {
            Keysym::Escape => {
                self.close_glyphs();
                return;
            }
            Keysym::Return | Keysym::KP_Enter => {
                let sel = g.sel;
                self.glyph_insert(sel);
                return;
            }
            Keysym::Left => g.move_sel(-1),
            Keysym::Right | Keysym::Tab => g.move_sel(1),
            Keysym::Up => g.move_sel(-(GLYPH_COLS as i32)),
            Keysym::Down => g.move_sel(GLYPH_COLS as i32),
            Keysym::Page_Up => g.move_sel(-((GLYPH_COLS * GLYPH_ROWS) as i32)),
            Keysym::Page_Down => g.move_sel((GLYPH_COLS * GLYPH_ROWS) as i32),
            Keysym::Home => g.move_sel(-(g.sel as i32)),
            Keysym::End => g.move_sel(g.filtered.len() as i32),
            Keysym::BackSpace => {
                if m.ctrl {
                    g.query.clear();
                } else {
                    g.query.pop();
                }
                g.refilter();
            }
            _ => {
                if let Some(c) = ch.filter(|c| !c.is_control() && !m.ctrl && !m.alt) {
                    g.query.push(c);
                    g.refilter();
                } else if m.ctrl && (ch == Some('.') || ch == Some(',') || sym == Keysym::period || sym == Keysym::comma) {
                    self.close_glyphs();
                    return;
                }
            }
        }
        self.request_redraw();
    }

    fn smart_enter(&mut self) {
        self.leave_structural();
        let tab = self.ui.tab();
        let cur = tab.editor.cursor();
        let line = tab.line_text(cur.line);
        let block = tab.lines.get(cur.line).map(|l| l.block);
        if matches!(block, Some(Block::Table | Block::TableSep)) {
            // Enter numa última linha vazia da tabela sai da tabela (como lista vazia).
            let is_last = !tab.lines.get(cur.line + 1).is_some_and(|l| matches!(l.block, Block::Table | Block::TableSep));
            let empty_row = line.trim().trim_matches('|').split('|').all(|c| c.trim().is_empty());
            if is_last && empty_row && block == Some(Block::Table) {
                let (_, tab) = self.ui.ed();
                tab.editor.set_selection(Selection::None);
                tab.editor.start_change();
                tab.editor.delete_range(Cursor::new(cur.line, 0), Cursor::new(cur.line, line.len()));
                let change = tab.editor.finish_change();
                tab.editor.set_cursor(Cursor::new(cur.line, 0));
                self.after_change(change, true);
                return;
            }
            let cols = md::table_cols(&line);
            let row = format!("\n|{}", "  |".repeat(cols));
            // No cabeçalho, a nova linha entra depois do separador.
            let tl = cur.line + usize::from(tab.lines.get(cur.line + 1).is_some_and(|l| l.block == Block::TableSep));
            let tl_len = tab.line_text(tl).len();
            let (_, tab) = self.ui.ed();
            tab.editor.set_selection(Selection::None);
            tab.editor.set_cursor(Cursor::new(tl, tl_len));
            tab.editor.start_change();
            tab.editor.insert_string(&row, None);
            let change = tab.editor.finish_change();
            tab.editor.set_cursor(Cursor::new(tl + 1, 2));
            self.after_change(change, true);
            return;
        }
        let indent = &line[..line.len() - line.trim_start().len()];
        if let Some(Block::Toggle(open)) = block {
            if cur.index == line.len() {
                if open {
                    let (_, tab) = self.ui.ed();
                    tab.editor.start_change();
                    tab.editor.insert_string(&format!("\n{indent}  "), None);
                    let change = tab.editor.finish_change();
                    self.after_change(change, true);
                } else {
                    // Fechado: a nova linha vai depois do conteúdo dobrado.
                    let mut last = cur.line;
                    while tab.lines.get(last + 1).is_some_and(|l| l.folded) {
                        last += 1;
                    }
                    let end = tab.line_text(last).len();
                    let (_, tab) = self.ui.ed();
                    tab.editor.set_cursor(Cursor::new(last, end));
                    tab.editor.start_change();
                    tab.editor.insert_string(&format!("\n{indent}"), None);
                    let change = tab.editor.finish_change();
                    self.after_change(change, true);
                }
                return;
            }
        }
        if !matches!(block, Some(Block::Code | Block::Fence)) && cur.index == line.len() {
            if let Some((prefix, empty)) = md::list_continuation(&line) {
                let (_, tab) = self.ui.ed();
                tab.editor.start_change();
                if empty {
                    tab.editor.delete_range(Cursor::new(cur.line, 0), Cursor::new(cur.line, line.len()));
                    tab.editor.set_cursor(Cursor::new(cur.line, 0));
                } else {
                    tab.editor.insert_string(&format!("\n{prefix}"), None);
                }
                let change = tab.editor.finish_change();
                self.after_change(change, true);
                return;
            }
        }
        // Enter numa linha vazia no fim do conteúdo de um toggle: sai dele
        // (a linha volta ao recuo do cabeçalho). Linha vazia no meio continua dentro.
        if !indent.is_empty() && line.trim().is_empty() && !matches!(block, Some(Block::Code)) {
            let tab = self.ui.tab();
            if let Some(h) = tab.toggle_parent(cur.line).filter(|&h| tab.toggle_end(h) == cur.line) {
                let head = tab.line_text(h);
                let hind = head.len() - head.trim_start_matches([' ', '\t']).len();
                let (_, tab) = self.ui.ed();
                tab.editor.set_selection(Selection::None);
                tab.editor.start_change();
                tab.editor.delete_range(Cursor::new(cur.line, 0), Cursor::new(cur.line, line.len()));
                if hind > 0 {
                    tab.editor.insert_at(Cursor::new(cur.line, 0), &" ".repeat(hind), None);
                }
                let change = tab.editor.finish_change();
                tab.editor.set_cursor(Cursor::new(cur.line, hind));
                self.after_change(change, true);
                return;
            }
        }
        // Mantém o recuo da linha atual (sub-itens, conteúdo de toggle).
        if !indent.is_empty() && cur.index >= indent.len() && !matches!(block, Some(Block::Code)) {
            let (_, tab) = self.ui.ed();
            tab.editor.start_change();
            tab.editor.insert_string(&format!("\n{indent}"), None);
            let change = tab.editor.finish_change();
            self.after_change(change, true);
            return;
        }
        self.edit(Action::Enter, true);
    }

    /// Abre/fecha um toggle trocando `▾`/`▸`.
    fn toggle_fold(&mut self, line: usize, idx: usize) {
        let tab = self.ui.tab();
        let text = tab.line_text(line);
        let Some(cur_ch) = text.get(idx..).and_then(|t| t.chars().next()) else { return };
        let new = if cur_ch.to_string() == md::TOGGLE_OPEN { md::TOGGLE_CLOSED } else { md::TOGGLE_OPEN };
        let cur = tab.editor.cursor();
        let (_, tab) = self.ui.ed();
        tab.editor.set_selection(Selection::None);
        tab.editor.start_change();
        tab.editor.delete_range(Cursor::new(line, idx), Cursor::new(line, idx + cur_ch.len_utf8()));
        tab.editor.insert_at(Cursor::new(line, idx), new, None);
        let change = tab.editor.finish_change();
        // Cursor dentro do conteúdo que vai dobrar volta para a linha do toggle.
        tab.editor.set_cursor(if cur.line > line { Cursor::new(line, text.len()) } else { cur });
        self.after_change(change, true);
    }

    /// Insere `text` no cursor e coloca o cursor em (linha + dl, índice).
    fn insert_block(&mut self, text: &str, dl: usize, idx: usize) {
        let tab = self.ui.tab();
        let mut cur = tab.editor.cursor();
        let line = tab.line_text(cur.line);
        let (_, tab) = self.ui.ed();
        tab.editor.set_selection(Selection::None);
        tab.editor.start_change();
        if line.trim().is_empty() && !line.is_empty() {
            tab.editor.delete_range(Cursor::new(cur.line, 0), Cursor::new(cur.line, line.len()));
            cur = Cursor::new(cur.line, 0);
            tab.editor.set_cursor(cur);
        }
        tab.editor.insert_string(text, None);
        let change = tab.editor.finish_change();
        tab.editor.set_cursor(Cursor::new(cur.line + dl, idx));
        self.after_change(change, true);
    }

    /// Menu `/`: aplica o item escolhido no lugar de `/consulta`.
    fn slash_apply(&mut self) {
        let matches = self.ui.slash_matches();
        let Some(sl) = self.ui.slash.take() else { return };
        let Some(&mi) = matches.get(sl.sel.min(matches.len().saturating_sub(1))) else {
            self.request_redraw();
            return;
        };
        let key = SLASH_ITEMS[mi].1;
        let cur = self.ui.tab().editor.cursor();
        {
            let (_, tab) = self.ui.ed();
            tab.editor.set_selection(Selection::None);
            tab.editor.start_change();
            tab.editor.delete_range(Cursor::new(sl.line, sl.start), Cursor::new(sl.line, cur.index.max(sl.start)));
            let change = tab.editor.finish_change();
            tab.editor.set_cursor(Cursor::new(sl.line, sl.start));
            self.after_change(change, true);
        }
        match key {
            "h1" => self.set_prefix(Some(md::Prefix::Heading(1))),
            "h2" => self.set_prefix(Some(md::Prefix::Heading(2))),
            "h3" => self.set_prefix(Some(md::Prefix::Heading(3))),
            "p" => self.set_prefix(None),
            "ul" => self.set_prefix(Some(md::Prefix::Bullet)),
            "ol" => self.set_prefix(Some(md::Prefix::Numbered)),
            "todo" => self.set_prefix(Some(md::Prefix::Task)),
            "timer" => self.add_timer(),
            "event" => self.add_event(),
            "toggle" => self.set_prefix(Some(md::Prefix::Toggle)),
            "quote" => self.set_prefix(Some(md::Prefix::Quote)),
            "hr" => self.insert_block("---\n", 1, 0),
            "hrfull" => self.insert_block("___\n", 1, 0),
            "page" => self.new_page(false),
            "draw" => self.insert_drawing(),
            "table" => self.insert_table(),
            "col2" | "col3" | "col4" => {
                let n = key.as_bytes()[3] - b'0';
                let mut t = String::from(":::\n");
                for i in 0..n {
                    if i > 0 {
                        t.push_str("|||\n");
                    }
                    t.push_str("\n");
                }
                t.push_str(":::\n");
                self.insert_block(&t, 1, 0);
            }
            "image" => {
                self.insert_block("![]()", 0, 4);
            }
            "code" => self.insert_block("```\n\n```", 1, 0),
            _ => {}
        }
    }

    /// Ctrl+Enter num toggle abre/fecha; senão alterna checkbox.

    /// Tab dentro de tabela: pula para a célula seguinte/anterior.
    fn table_tab(&mut self, back: bool) -> bool {
        let tab = self.ui.tab();
        let cur = tab.editor.cursor();
        if !matches!(tab.lines.get(cur.line).map(|l| l.block), Some(Block::Table | Block::TableSep)) {
            return false;
        }
        let line = tab.line_text(cur.line);
        let pipes = &tab.lines[cur.line].pipes;
        let k = pipes.iter().filter(|&&p| p < cur.index).count();
        let cell_start = |p: usize| p + 1 + usize::from(line.as_bytes().get(p + 1) == Some(&b' '));
        let target: Option<Cursor> = if !back {
            if k < pipes.len().saturating_sub(1) {
                Some(Cursor::new(cur.line, cell_start(pipes[k])))
            } else {
                let nl = cur.line + 1 + usize::from(tab.lines.get(cur.line + 1).is_some_and(|l| l.block == Block::TableSep));
                let next = tab.line_text(nl);
                let next_pipes = tab.lines.get(nl).map(|l| l.pipes.clone()).unwrap_or_default();
                if md::is_table_line(&next) && !next_pipes.is_empty() {
                    Some(Cursor::new(nl, next_pipes[0] + 1 + usize::from(next.as_bytes().get(next_pipes[0] + 1) == Some(&b' '))))
                } else {
                    None
                }
            }
        } else if k >= 2 {
            Some(Cursor::new(cur.line, cell_start(pipes[k - 2])))
        } else if cur.line > 0 {
            let pl = cur.line - 1 - usize::from(cur.line >= 2 && tab.lines.get(cur.line - 1).is_some_and(|l| l.block == Block::TableSep));
            let prev_pipes = tab.lines.get(pl).map(|l| l.pipes.clone()).unwrap_or_default();
            if prev_pipes.len() >= 2 {
                let prev = tab.line_text(pl);
                let p = prev_pipes[prev_pipes.len() - 2];
                Some(Cursor::new(pl, p + 1 + usize::from(prev.as_bytes().get(p + 1) == Some(&b' '))))
            } else {
                None
            }
        } else {
            None
        };
        match target {
            Some(c) => {
                let tab = self.ui.tab_mut();
                tab.editor.set_selection(Selection::None);
                tab.editor.set_cursor(c);
                self.wake_cursor();
                self.request_redraw();
            }
            None if !back => self.smart_enter(),
            None => {}
        }
        true
    }

    /// Substitui o conteúdo da linha `line` (dentro de uma mudança já aberta).
    fn replace_line(tab: &mut Page, line: usize, new: &str) {
        let old_len = tab.line_text(line).len();
        tab.editor.delete_range(Cursor::new(line, 0), Cursor::new(line, old_len));
        tab.editor.insert_at(Cursor::new(line, 0), new, None);
    }

    /// Alt+↑/↓: move a linha do cursor uma posição.
    fn move_line(&mut self, delta: i32) {
        let tab = self.ui.tab();
        let cur = tab.editor.cursor();
        let n = tab.editor.with_buffer(|b| b.lines.len());
        let j = cur.line as i32 + delta;
        if j < 0 || j >= n as i32 {
            return;
        }
        let j = j as usize;
        if tab.lines.get(j).is_some_and(|l| l.skip_cursor()) || tab.lines.get(cur.line).is_some_and(|l| l.skip_cursor()) {
            return;
        }
        let a = tab.line_text(cur.line);
        let b = tab.line_text(j);
        let (_, tab) = self.ui.ed();
        tab.editor.set_selection(Selection::None);
        tab.editor.start_change();
        Self::replace_line(tab, j, &a);
        Self::replace_line(tab, cur.line, &b);
        let change = tab.editor.finish_change();
        tab.editor.set_cursor(Cursor::new(j, cur.index.min(a.len())));
        self.after_change(change, true);
    }

    /// Ctrl+D: duplica a linha do cursor logo abaixo.
    fn duplicate_line(&mut self) {
        let tab = self.ui.tab();
        let cur = tab.editor.cursor();
        let text = tab.line_text(cur.line);
        let (_, tab) = self.ui.ed();
        tab.editor.set_selection(Selection::None);
        tab.editor.start_change();
        tab.editor.insert_at(Cursor::new(cur.line, text.len()), &format!("\n{text}"), None);
        let change = tab.editor.finish_change();
        tab.editor.set_cursor(Cursor::new(cur.line + 1, cur.index));
        self.after_change(change, true);
    }

    /// Ctrl+Shift+K: apaga a linha do cursor inteira.
    fn delete_line(&mut self) {
        let tab = self.ui.tab();
        let cur = tab.editor.cursor();
        let n = tab.editor.with_buffer(|b| b.lines.len());
        let len = tab.line_text(cur.line).len();
        if tab.lines.get(cur.line).is_some_and(|l| l.skip_cursor()) {
            return;
        }
        // Única linha da sua coluna: só esvazia, para a coluna continuar existindo.
        if tab.column_of(cur.line).is_some_and(|(bi, ci)| tab.columns[bi].cols[ci].map.len() == 1) {
            let (_, tab) = self.ui.ed();
            tab.editor.set_selection(Selection::None);
            tab.editor.start_change();
            tab.editor.delete_range(Cursor::new(cur.line, 0), Cursor::new(cur.line, len));
            let change = tab.editor.finish_change();
            self.after_change(change, true);
            return;
        }
        let (_, tab) = self.ui.ed();
        tab.editor.set_selection(Selection::None);
        tab.editor.start_change();
        let (start, end, target) = if cur.line + 1 < n {
            (Cursor::new(cur.line, 0), Cursor::new(cur.line + 1, 0), cur.line)
        } else if cur.line > 0 {
            let prev_len = tab.line_text(cur.line - 1).len();
            (Cursor::new(cur.line - 1, prev_len), Cursor::new(cur.line, len), cur.line - 1)
        } else {
            (Cursor::new(0, 0), Cursor::new(0, len), 0)
        };
        tab.editor.delete_range(start, end);
        let change = tab.editor.finish_change();
        let tl = tab.line_text(target).len();
        tab.editor.set_cursor(Cursor::new(target, cur.index.min(tl)));
        self.after_change(change, true);
    }

    /// Envolve a seleção (ou o cursor) com `open`…`close`; se já estiver
    /// envolta, remove (alterna). Seleções de várias linhas: por linha.
    fn wrap_selection(&mut self, open: &str, close: &str) {
        let tab = self.ui.tab();
        let cur = tab.editor.cursor();
        let (start, end) = tab.editor.selection_bounds().unwrap_or((cur, cur));
        let (_, tab) = self.ui.ed();
        tab.editor.start_change();
        if start == end {
            tab.editor.insert_at(cur, &format!("{open}{close}"), None);
            tab.editor.set_selection(Selection::None);
            tab.editor.set_cursor(Cursor::new(cur.line, cur.index + open.len()));
        } else {
            let mut delta_start = 0i64;
            let mut delta_end = 0i64;
            for line in (start.line..=end.line).rev() {
                let text = tab.line_text(line);
                let s = if line == start.line { start.index } else { text.len() - text.trim_start().len() };
                let e = if line == end.line { end.index } else { text.len() };
                if s >= e {
                    continue;
                }
                // `*` e `**` se confundem: decide pela contagem de asteriscos em volta.
                let already = if open.bytes().all(|b| b == b'*') {
                    let before = text[..s].bytes().rev().take_while(|b| *b == b'*').count();
                    let after = text[e..].bytes().take_while(|b| *b == b'*').count();
                    if open.len() == 1 { before % 2 == 1 && after % 2 == 1 } else { before >= 2 && after >= 2 }
                } else {
                    text[..s].ends_with(open) && text[e..].starts_with(close)
                };
                if already {
                    tab.editor.delete_range(Cursor::new(line, e), Cursor::new(line, e + close.len()));
                    tab.editor.delete_range(Cursor::new(line, s - open.len()), Cursor::new(line, s));
                } else {
                    tab.editor.insert_at(Cursor::new(line, e), close, None);
                    tab.editor.insert_at(Cursor::new(line, s), open, None);
                }
                let d = if already { -(open.len() as i64) } else { open.len() as i64 };
                if line == start.line {
                    delta_start = d;
                }
                if line == end.line {
                    delta_end = d;
                }
            }
            let ns = Cursor::new(start.line, (start.index as i64 + delta_start).max(0) as usize);
            let ne = Cursor::new(end.line, (end.index as i64 + delta_end).max(0) as usize);
            tab.editor.set_selection(Selection::Normal(ns));
            tab.editor.set_cursor(ne);
        }
        let change = tab.editor.finish_change();
        self.after_change(change, true);
    }

    /// Define/alterna o prefixo de bloco (título, lista, checkbox, citação)
    /// nas linhas selecionadas ou na linha do cursor.
    fn set_prefix(&mut self, kind: Option<md::Prefix>) {
        let tab = self.ui.tab();
        let cur = tab.editor.cursor();
        let (start, end) = tab.editor.selection_bounds().unwrap_or((cur, cur));
        let (_, tab) = self.ui.ed();
        tab.editor.start_change();
        let mut new_cursor = cur;
        for line in start.line..=end.line {
            let text = tab.line_text(line);
            let (indent, plen, have) = md::line_prefix(&text);
            let new = match kind {
                Some(k) if have != Some(k) => k.text(),
                _ => String::new(),
            };
            if plen > 0 {
                tab.editor.delete_range(Cursor::new(line, indent), Cursor::new(line, indent + plen));
            }
            if !new.is_empty() {
                tab.editor.insert_at(Cursor::new(line, indent), &new, None);
            }
            if line == cur.line {
                let idx = if cur.index >= indent + plen {
                    cur.index + new.len() - plen
                } else if cur.index > indent {
                    indent + new.len()
                } else {
                    cur.index
                };
                new_cursor = Cursor::new(line, idx);
            }
        }
        tab.editor.set_selection(Selection::None);
        tab.editor.set_cursor(new_cursor);
        let change = tab.editor.finish_change();
        self.after_change(change, true);
    }

    /// Insere uma tabela 3×2 vazia abaixo da linha atual e entra na 1ª célula.
    fn insert_table(&mut self) {
        let tab = self.ui.tab();
        let cur = tab.editor.cursor();
        let line = tab.line_text(cur.line);
        let template = md::table_template(3, 2);
        if line.trim().is_empty() {
            self.insert_block(&template, 0, 2);
        } else {
            let (_, tab) = self.ui.ed();
            tab.editor.set_cursor(Cursor::new(cur.line, line.len()));
            self.insert_block(&format!("\n{template}"), 1, 2);
        }
    }

    fn open_picker(&mut self) {
        let tab = self.ui.tab();
        let cur = tab.editor.cursor();
        let (start, end) = tab.editor.selection_bounds().unwrap_or((cur, cur));
        // Cor inicial: a que já envolve a seleção, senão laranja.
        let text = tab.line_text(start.line);
        let (mut h, mut sv, mut vv) = (28.0, 0.9, 1.0);
        if start.line == end.line {
            if let Some(n) = md::color_wrap_len(&text[..start.index], &text[end.index..]) {
                let open = &text[start.index - n..start.index];
                if let Some(c) = tab.lines.get(start.line).and_then(|l| l.spans.iter().find(|(r, _)| r.start >= start.index && r.start < end.index.max(start.index + 1)).and_then(|(_, f)| f.color)).or_else(|| md::parse_color_name(open)) {
                    (h, sv, vv) = rgb_to_hsv(c);
                }
            }
        }
        let mut pk = Picker::new(0, 1.0, false);
        (pk.h, pk.s, pk.v) = (h, sv, vv);
        self.ui.picker = Some(pk);
        self.update_preview();
    }

    /// Roda de cores para o fundo da nota (prévia ao vivo na janela toda).
    fn open_bg_picker(&mut self) {
        let c = self.ui.tab().bg;
        self.ui.picker = Some(Picker::new(c >> 8, (c & 0xff) as f32 / 255.0, true));
        self.request_redraw();
    }

    /// Define o fundo da nota atual e grava (notas sem arquivo gravam na
    /// primeira vez que forem salvas).
    fn set_note_bg(&mut self, c: u32) {
        self.ui.picker = None;
        let tab = self.ui.tab_mut();
        tab.bg = c;
        let path = tab.path.clone();
        tab.status = match c & 0xff {
            _ if c == store::DEFAULT_BG => "fundo padrão".to_string(),
            0 => "fundo transparente".to_string(),
            0xff => format!("fundo #{:06x}", c >> 8),
            _ => format!("fundo #{c:08x}"),
        };
        if let Some(p) = path {
            self.ui.store.set_bg(&p, c);
        }
        self.request_redraw();
    }

    /// Tecla na roda de cores. `#` abre o campo hex; com ele aberto, dígitos
    /// hex entram nele (a cor vai para a roda assim que fica válida).
    fn picker_key(&mut self, sym: Keysym, ch: Option<char>, digit: Option<u8>, m: &Modifiers) {
        let Some(pk) = self.ui.picker.as_mut() else { return };
        let bg = pk.bg;
        // Copiar / colar / selecionar tudo valem com o campo fechado também.
        if m.ctrl && !m.alt && !m.shift {
            match ch.map(|c| c.to_ascii_lowercase()) {
                Some('c') | Some('x') => {
                    let text = format!("#{}", pk.shown_hex());
                    if ch == Some('x') {
                        pk.typed = Some(String::new());
                        pk.typed_all = false;
                    }
                    self.copy_text(text);
                    self.request_redraw();
                    return;
                }
                Some('v') => {
                    // O colado chega por paste_done, que vê a roda aberta.
                    self.paste(false);
                    return;
                }
                Some('a') => {
                    pk.focus_hex();
                    self.request_redraw();
                    return;
                }
                _ => {}
            }
        }
        if let Some(t) = pk.typed.as_mut() {
            let all = std::mem::take(&mut pk.typed_all);
            match (sym, ch) {
                (Keysym::BackSpace | Keysym::Delete, _) if all => t.clear(),
                (Keysym::BackSpace, _) => {
                    if t.pop().is_none() {
                        pk.typed = None;
                    }
                }
                (Keysym::Left | Keysym::Right | Keysym::Home | Keysym::End, _) => {}
                (_, Some(c)) if c.is_ascii_hexdigit() && !m.ctrl => {
                    if all {
                        t.clear();
                    }
                    if t.len() < 8 {
                        t.push(c.to_ascii_lowercase());
                    }
                }
                (_, Some('#')) => t.clear(),
                _ => {
                    pk.typed_all = all;
                    return self.picker_key_base(sym, ch, digit, m, bg);
                }
            }
            if let Some(v) = pk.typed_rgba() {
                pk.set_rgba(if bg { v } else { v | 0xff });
            }
            if bg {
                self.request_redraw();
            } else {
                self.update_preview();
                self.request_redraw();
            }
            return;
        }
        self.picker_key_base(sym, ch, digit, m, bg);
    }

    fn picker_key_base(&mut self, sym: Keysym, ch: Option<char>, digit: Option<u8>, m: &Modifiers, bg: bool) {
        match (sym, digit, ch) {
            (Keysym::Escape, ..) => self.close_picker(),
            (Keysym::Return | Keysym::KP_Enter, ..) => self.apply_picker(),
            (_, Some(0), _) if bg => self.set_note_bg(store::DEFAULT_BG),
            (_, Some(0), _) => self.remove_color(),
            (_, _, Some('#')) => {
                if let Some(pk) = self.ui.picker.as_mut() {
                    pk.focus_hex();
                }
                self.request_redraw();
            }
            (_, _, Some('t' | 'T')) if bg && !m.ctrl => {
                if let Some(pk) = self.ui.picker.as_mut() {
                    pk.a = 0.0;
                }
                self.request_redraw();
            }
            _ => {
                if m.ctrl && m.shift && matches!(ch, Some('c' | 'b')) {
                    self.close_picker();
                }
            }
        }
    }

    fn close_picker(&mut self) {
        self.ui.picker = None;
        if let Some((a, b, _)) = self.ui.tab_mut().preview.take() {
            self.restyle_preview_lines(a.line..b.line + 1);
        }
        self.request_redraw();
    }

    /// Reestiliza só as linhas da prévia de cor (cada movimento do mouse na
    /// roda chega aqui: refazer a nota inteira travava o app).
    fn restyle_preview_lines(&mut self, range: std::ops::Range<usize>) {
        let fp = self.ui.font_px();
        let Ui { images, tabs, active, .. } = &mut self.ui;
        let tab = &mut tabs[*active];
        let cur = tab.cur;
        tab.pages[cur].restyle_lines(images, fp, range);
    }

    /// Mostra a cor atual da roda na seleção, sem alterar o texto.
    fn update_preview(&mut self) {
        if self.ui.picker.as_ref().is_some_and(|p| p.bg) {
            // Fundo: a prévia é a janela inteira, pintada direto da roda.
            self.request_redraw();
            return;
        }
        let Some(hex) = self.ui.picker.as_ref().map(Picker::hex) else { return };
        let tab = self.ui.tab_mut();
        let cur = tab.editor.cursor();
        let (start, end) = tab.editor.selection_bounds().unwrap_or((cur, cur));
        if tab.preview == Some((start, end, hex)) {
            return;
        }
        let old = tab.preview.replace((start, end, hex));
        let lo = old.map_or(start.line, |(a, _, _)| a.line.min(start.line));
        let hi = old.map_or(end.line, |(_, b, _)| b.line.max(end.line));
        self.restyle_preview_lines(lo..hi + 1);
        self.request_redraw();
    }

    /// Aplica a cor da roda à seleção: substitui o `{#hex ` existente ou envolve.
    fn apply_picker(&mut self) {
        if let Some(c) = self.ui.picker.as_ref().filter(|p| p.bg).map(|p| p.typed_rgba().unwrap_or_else(|| p.rgba())) {
            self.set_note_bg(c);
            return;
        }
        let Some(hex) = self.ui.picker.as_ref().map(Picker::hex) else { return };
        self.ui.picker = None;
        self.ui.tab_mut().preview = None;
        let tab = self.ui.tab();
        let cur = tab.editor.cursor();
        let (start, end) = tab.editor.selection_bounds().unwrap_or((cur, cur));
        let open = format!("{{#{hex:06x} ");
        if start.line == end.line {
            let text = tab.line_text(start.line);
            if let Some(n) = md::color_wrap_len(&text[..start.index], &text[end.index..]) {
                let (_, tab) = self.ui.ed();
                tab.editor.start_change();
                tab.editor.delete_range(Cursor::new(start.line, start.index - n), start);
                tab.editor.insert_at(Cursor::new(start.line, start.index - n), &open, None);
                let change = tab.editor.finish_change();
                let shift = open.len() as i64 - n as i64;
                let ns = Cursor::new(start.line, (start.index as i64 + shift) as usize);
                let ne = Cursor::new(end.line, (end.index as i64 + shift) as usize);
                tab.editor.set_selection(Selection::Normal(ns));
                tab.editor.set_cursor(ne);
                self.after_change(change, true);
                return;
            }
        }
        self.wrap_selection(&open, "}");
    }

    /// Remove marcações de cor da seleção.
    fn remove_color(&mut self) {
        self.ui.picker = None;
        self.ui.tab_mut().preview = None;
        let tab = self.ui.tab();
        let Some((start, end)) = tab.editor.selection_bounds() else {
            self.close_picker();
            return;
        };
        let Some(sel) = tab.editor.copy_selection() else { return };
        let mut s = start;
        let mut e = end;
        let mut sel_text = sel;
        // Seleção exatamente dentro de `{cor … }`: remove também o envoltório.
        if start.line == end.line {
            let text = tab.line_text(start.line);
            if let Some(n) = md::color_wrap_len(&text[..start.index], &text[end.index..]) {
                s = Cursor::new(start.line, start.index - n);
                e = Cursor::new(end.line, end.index + 1);
                sel_text = text[s.index..e.index].to_string();
            }
        }
        let clean = md::strip_colors(&sel_text);
        let (_, tab) = self.ui.ed();
        tab.editor.start_change();
        tab.editor.delete_range(s, e);
        let ne = tab.editor.insert_at(s, &clean, None);
        tab.editor.set_selection(Selection::Normal(s));
        tab.editor.set_cursor(ne);
        let change = tab.editor.finish_change();
        self.after_change(change, true);
    }

    /// Marca/desmarca o checkbox da linha `line` (índice do `[`).
    fn toggle_checkbox(&mut self, line: usize, idx: usize) {
        let tab = self.ui.tab();
        let text = tab.line_text(line);
        let Some(c) = text.as_bytes().get(idx + 1) else { return };
        let new = if *c == b' ' { "x" } else { " " };
        let cur = tab.editor.cursor();
        let (_, tab) = self.ui.ed();
        tab.editor.start_change();
        tab.editor.delete_range(Cursor::new(line, idx + 1), Cursor::new(line, idx + 2));
        tab.editor.insert_at(Cursor::new(line, idx + 1), new, None);
        let change = tab.editor.finish_change();
        tab.editor.set_cursor(cur);
        self.after_change(change, true);
    }

    /// Ctrl+Enter: alterna checkbox da linha atual (ou cria um).
    fn toggle_task_line(&mut self) {
        let tab = self.ui.tab();
        let cur = tab.editor.cursor();
        let text = tab.line_text(cur.line);
        if let Some(idx) = tab.lines.get(cur.line).filter(|l| matches!(l.block, Block::Toggle(_))).and_then(|l| l.toggle_idx) {
            self.toggle_fold(cur.line, idx);
            return;
        }
        if let Some((idx, _)) = tab.lines.get(cur.line).and_then(|l| l.checkbox) {
            self.toggle_checkbox(cur.line, idx);
            return;
        }
        let indent = text.len() - text.trim_start().len();
        let (at, ins) = match tab.lines.get(cur.line).map(|l| l.block) {
            Some(Block::Bullet) => (indent + 2, "[ ] "),
            _ => (indent, "- [ ] "),
        };
        let (_, tab) = self.ui.ed();
        tab.editor.start_change();
        tab.editor.insert_at(Cursor::new(cur.line, at), ins, None);
        let change = tab.editor.finish_change();
        let new_idx = if cur.index >= at { cur.index + ins.len() } else { cur.index };
        tab.editor.set_cursor(Cursor::new(cur.line, new_idx));
        self.after_change(change, true);
    }

    // ---------- abas / notas ----------

    fn new_note(&mut self) {
        if self.ui.tab().is_empty_new() {
            return;
        }
        self.flush();
        self.ui.open_in_tab(None);
        self.ui.persist_state();
        self.wake_cursor();
        self.request_redraw();
    }

    /// Arquivos `.md` mudaram no disco. Para cada aba com uma dessas notas e
    /// mtime diferente da última leitura/gravação do app: sem edição pendente,
    /// recarrega mantendo o cursor; com edição pendente, a versão do app vence
    /// e a de fora é guardada na lixeira como conflito (nada se perde).
    fn on_disk_change(&mut self, names: &[String]) {
        let mut touched = false;
        for i in 0..self.ui.tabs.len() {
            let Some(path) = self.ui.tabs[i].path.clone() else { continue };
            let Some(name) = path.file_name().map(|n| n.to_string_lossy().into_owned()) else { continue };
            if !names.contains(&name) {
                continue;
            }
            let disk = file_mtime(&path);
            if disk == self.ui.tabs[i].disk_mtime {
                continue; // gravação do próprio app
            }
            touched = true;
            let dirty = self.ui.tabs[i].text() != self.ui.tabs[i].saved_text;
            let Some(mtime) = disk else {
                // Apagada/movida por fora: a aba fica com o texto, sem arquivo.
                let tab = &mut self.ui.tabs[i];
                tab.path = None;
                tab.disk_mtime = None;
                tab.saved_text = if dirty { String::new() } else { tab.text() };
                tab.status = "removida fora do app".to_string();
                continue;
            };
            if dirty {
                let stem = path.file_stem().and_then(|s| s.to_str()).unwrap_or("nota").to_string();
                let copy = self.ui.store.trash_dir.join(format!("{stem}.conflito-{}.md", store::stamp()));
                let _ = std::fs::copy(&path, copy);
                let tab = &mut self.ui.tabs[i];
                tab.disk_mtime = Some(mtime);
                tab.conflict = true;
                tab.status = "conflito: versão de fora guardada na lixeira".to_string();
                continue;
            }
            let text = self.ui.store.read(&path).unwrap_or_default();
            let fp = self.ui.font_px();
            let Ui { font_system, images, tabs, .. } = &mut self.ui;
            let tab = &mut tabs[i];
            let cur = tab.editor.cursor();
            tab.load(&text, font_system, images, fp);
            let n = tab.lines.len().max(1);
            let line = cur.line.min(n - 1);
            let len = tab.line_text(line).len();
            let mut index = cur.index.min(len);
            while index > 0 && !tab.line_text(line).is_char_boundary(index) {
                index -= 1;
            }
            tab.editor.set_cursor(Cursor::new(line, index));
            tab.disk_mtime = Some(mtime);
            tab.status = format!("atualizada fora do app · {}", store::now_hm());
        }
        if self.ui.list_open {
            // Atualiza a lista sem apagar a busca em andamento.
            let sel = self.ui.list_sel;
            self.ui.notes = self.ui.store.list();
            self.ui.refilter();
            self.ui.list_sel = sel.min(self.ui.filtered.len().saturating_sub(1));
            touched = true;
        }
        if touched {
            self.ensure_fonts_for_tabs();
            self.kick_agenda();
            self.request_redraw();
        }
    }

    fn open_note(&mut self, path: PathBuf) {
        self.flush();
        self.ui.open_in_tab(Some(path));
        self.ensure_fonts_for_tabs();
        self.kick_agenda();
        self.ui.persist_state();
        self.wake_cursor();
        self.request_redraw();
    }

    fn close_tab(&mut self, i: usize) {
        self.flush();
        self.ui.close_tab(i);
        self.wake_cursor();
        self.request_redraw();
    }

    fn switch_tab(&mut self, i: usize) {
        if i < self.ui.tabs.len() && i != self.ui.active {
            self.ui.active = i;
            self.ui.persist_state();
            self.wake_cursor();
            self.request_redraw();
        }
    }

    // ---------- menu do botão direito ----------

    fn open_ctx(&mut self, px: i32, py: i32) {
        let has_sel = self.ui.tab().editor.selection_bounds().is_some_and(|(a, b)| a != b);
        self.ui.slash = None;
        self.ui.ctx = Some(Ctx { x: px, y: py, query: String::new(), sel: 0, top: 0, has_sel, rows: Vec::new(), panel: Rect::default() });
        self.set_cursor_icon(CursorIcon::Default);
        self.request_redraw();
    }

    fn ctx_key(&mut self, ev: &KeyEvent) {
        let n = self.ui.ctx_matches().len();
        let Some(c) = self.ui.ctx.as_mut() else { return };
        match ev.keysym {
            Keysym::Escape => self.ui.ctx = None,
            Keysym::Up => c.sel = (c.sel + n.max(1) - 1) % n.max(1),
            Keysym::Down | Keysym::Tab => c.sel = (c.sel + 1) % n.max(1),
            Keysym::Page_Up => c.sel = c.sel.saturating_sub(8),
            Keysym::Page_Down => c.sel = (c.sel + 8).min(n.saturating_sub(1)),
            Keysym::Home => c.sel = 0,
            Keysym::End => c.sel = n.saturating_sub(1),
            Keysym::Return | Keysym::KP_Enter => {
                let sel = c.sel;
                self.ctx_apply(sel);
                return;
            }
            Keysym::BackSpace => {
                c.query.pop();
                c.sel = 0;
            }
            _ => {
                if let Some(t) = ev.utf8.as_ref().filter(|t| !t.is_empty() && !t.chars().any(char::is_control)) {
                    c.query.push_str(t);
                    c.sel = 0;
                }
            }
        }
        self.request_redraw();
    }

    /// Executa o item `vi` (posição na lista filtrada) e fecha o menu.
    fn ctx_apply(&mut self, vi: usize) {
        let matches = self.ui.ctx_matches();
        self.ui.ctx = None;
        self.request_redraw();
        let Some(&mi) = matches.get(vi) else { return };
        match CTX_ITEMS[mi].2 {
            "copy" => {
                self.copy();
            }
            "cut" => self.cut(),
            "paste" => self.paste(false),
            "all" => self.select_all(),
            "bold" => self.wrap_selection("**", "**"),
            "italic" => self.wrap_selection("*", "*"),
            "strike" => self.wrap_selection("~~", "~~"),
            "code" => self.wrap_selection("`", "`"),
            "link" => self.wrap_selection("[", "](https://)"),
            "color" => self.open_picker(),
            "bg" => self.open_bg_picker(),
            "nocolor" => self.remove_color(),
            "upper" => self.transform_selection(|t| t.to_uppercase()),
            "lower" => self.transform_selection(|t| t.to_lowercase()),
            "title" => self.transform_selection(title_case),
            "h1" => self.set_prefix(Some(md::Prefix::Heading(1))),
            "h2" => self.set_prefix(Some(md::Prefix::Heading(2))),
            "h3" => self.set_prefix(Some(md::Prefix::Heading(3))),
            "p" => self.set_prefix(None),
            "ul" => self.set_prefix(Some(md::Prefix::Bullet)),
            "ol" => self.set_prefix(Some(md::Prefix::Numbered)),
            "todo" => self.set_prefix(Some(md::Prefix::Task)),
            "timer" => self.timer_toggle_here(),
            "event" => self.add_event(),
            "quote" => self.set_prefix(Some(md::Prefix::Quote)),
            "dup" => self.duplicate_line(),
            "delline" => self.delete_line(),
            "emoji" => self.open_glyphs(GlyphKind::Emoji),
            "hrfull" => self.toggle_full_rule(),
            "page" => self.new_page(false),
            "draw" => self.insert_drawing(),
            _ => {}
        }
        self.after_input();
    }

    /// Troca o texto selecionado (linha a linha) por `f(texto)`, mantendo a seleção.
    fn transform_selection(&mut self, f: impl Fn(&str) -> String) {
        let Some((a, b)) = self.ui.tab().editor.selection_bounds().filter(|(a, b)| a != b) else { return };
        let (_, tab) = self.ui.ed();
        tab.editor.start_change();
        let mut end = b;
        for line in (a.line..=b.line).rev() {
            let text = tab.line_text(line);
            let s = if line == a.line { a.index } else { 0 };
            let e = if line == b.line { b.index } else { text.len() };
            let new = f(&text[s..e]);
            tab.editor.delete_range(Cursor::new(line, s), Cursor::new(line, e));
            tab.editor.insert_at(Cursor::new(line, s), &new, None);
            if line == b.line {
                end = Cursor::new(line, s + new.len());
            }
        }
        let change = tab.editor.finish_change();
        tab.editor.set_selection(Selection::Normal(a));
        tab.editor.set_cursor(end);
        self.after_change(change, true);
    }

    // ---------- páginas lado a lado ----------

    fn switch_page(&mut self, pi: usize) {
        let tab = self.ui.tab_mut();
        if pi >= tab.pages.len() {
            return;
        }
        tab.cur = pi;
        tab.reveal = true;
        self.ui.img_sel = None;
        self.ui.slash = None;
        self.wake_cursor();
        self.after_input();
        self.request_redraw();
    }

    /// Página nova (vazia) logo depois da atual, ou no fim (`at_end`, botão "+").
    fn new_page(&mut self, at_end: bool) {
        let fp = self.ui.font_px();
        let Ui { font_system, tabs, active, .. } = &mut self.ui;
        let tab = &mut tabs[*active];
        let page = Page::new(font_system, fp);
        let next = if at_end { tab.pages.len() } else { tab.cur + 1 };
        tab.pages.insert(next, page);
        self.page_changed();
        self.switch_page(next);
    }

    /// Atalho de página (Alt+←/→, Alt+1…9): vai para a página `pi`, com o
    /// cursor no fim da última linha escrita e a página no meio da janela.
    fn go_page(&mut self, pi: usize) {
        if pi >= self.ui.tab().pages.len() {
            return;
        }
        self.switch_page(pi);
        let tab = self.ui.tab_mut();
        tab.center = true;
        let n = tab.editor.with_buffer(|b| b.lines.len());
        let last = (0..n).rev().find(|&i| !tab.line_text(i).trim().is_empty() && !tab.lines.get(i).is_some_and(|l| l.skip_cursor())).unwrap_or(0);
        let len = tab.line_text(last).len();
        tab.editor.set_selection(Selection::None);
        tab.editor.set_cursor(Cursor::new(last, len));
        self.request_redraw();
    }

    /// Lixeira da página `pi` (nunca a primeira). O texto dela vai para a
    /// lixeira das notas antes de sumir.
    fn delete_page_at(&mut self, pi: usize) {
        if pi == 0 || pi >= self.ui.tab().pages.len() {
            return;
        }
        let text = self.ui.tab().pages[pi].page_text();
        if !text.trim().is_empty() {
            let stem = self.ui.tab().path.as_ref().and_then(|p| p.file_stem()).and_then(|s| s.to_str()).unwrap_or("nota").to_string();
            let dest = self.ui.store.trash_dir.join(format!("{stem}.pagina-{}-{}.md", pi + 1, store::stamp()));
            let _ = std::fs::write(dest, &text);
        }
        let tab = self.ui.tab_mut();
        tab.pages.remove(pi);
        if tab.cur >= pi {
            tab.cur = tab.cur.saturating_sub(1);
        }
        let to = tab.cur.min(tab.pages.len() - 1);
        tab.status = format!("página {} apagada (o texto está na lixeira)", pi + 1);
        self.page_changed();
        self.save_page_widths();
        self.switch_page(to);
    }

    /// Apaga a página atual (só se houver outra).
    fn delete_page(&mut self) {
        let tab = self.ui.tab_mut();
        if tab.pages.len() < 2 {
            return;
        }
        let cur = tab.cur;
        tab.pages.remove(cur);
        tab.cur = cur.saturating_sub(1).min(tab.pages.len() - 1);
        let to = tab.cur;
        self.page_changed();
        self.switch_page(to);
    }

    /// Grava a largura das páginas da nota atual (nota sem arquivo: grava
    /// junto na primeira vez que for salva).
    fn save_page_widths(&mut self) {
        let Ui { tabs, active, store, .. } = &mut self.ui;
        tabs[*active].save_ems(store);
        self.request_redraw();
    }

    /// Mudou o número de páginas: a nota precisa ser salva.
    fn page_changed(&mut self) {
        self.ui.tab_mut().on_text_changed();
        self.schedule_autosave();
        self.request_redraw();
    }

    /// Ctrl+-: régua de tela inteira. Numa régua, alterna `---` ↔ `___`;
    /// em outra linha, insere `___` abaixo.
    fn toggle_full_rule(&mut self) {
        let tab = self.ui.tab();
        let cur = tab.editor.cursor();
        let line = tab.line_text(cur.line);
        if tab.lines.get(cur.line).is_some_and(|l| l.block == Block::Rule && l.col.is_none()) {
            let full = tab.lines[cur.line].full_rule;
            let new = if full { "---" } else { "___" };
            let (_, tab) = self.ui.ed();
            tab.editor.set_selection(Selection::None);
            tab.editor.start_change();
            Self::replace_line(tab, cur.line, new);
            let change = tab.editor.finish_change();
            tab.editor.set_cursor(Cursor::new(cur.line, new.len()));
            self.after_change(change, true);
        } else if line.trim().is_empty() {
            self.insert_block("___\n", 1, 0);
        } else {
            self.ui.tab_mut().editor.set_cursor(Cursor::new(cur.line, line.len()));
            self.insert_block("\n___\n", 2, 0);
        }
    }

    fn cycle_tab(&mut self, delta: i32) {
        let n = self.ui.tabs.len() as i32;
        let i = (self.ui.active as i32 + delta).rem_euclid(n) as usize;
        self.switch_tab(i);
    }

    fn trash_current(&mut self) {
        self.flush();
        let tab = self.ui.tab_mut();
        let path = tab.path.take();
        // Evita que o fechamento da aba regrave a nota que acabou de sair.
        tab.saved_text = tab.text();
        if let Some(p) = path {
            let _ = self.ui.store.trash(&p);
        }
        let i = self.ui.active;
        self.ui.close_tab(i);
        if self.ui.tabs.len() == 1 && self.ui.tab().is_empty_new() {
            if let Some(next) = self.ui.store.list().into_iter().next() {
                self.ui.open_in_tab(Some(next.path));
                self.ensure_fonts_for_tabs();
            }
        }
        self.wake_cursor();
        self.request_redraw();
    }

    fn zoom_by(&mut self, delta: i32) {
        let z = if delta == 0 { ZOOM_DEFAULT } else { self.ui.zoom + delta };
        self.ui.set_zoom(z);
        self.request_redraw();
    }

    // ---------- clipboard ----------

    fn copy(&mut self) -> bool {
        let Some(text) = self.ui.tab().editor.copy_selection() else { return false };
        self.copy_text(text)
    }

    /// Põe `text` na área de transferência.
    fn copy_text(&mut self, text: String) -> bool {
        let (Some(ddm), Some(dd)) = (&self.ddm, &self.data_device) else { return false };
        let src = ddm.create_copy_paste_source(&self.qh, MIMES);
        src.set_selection(dd, self.last_serial);
        self.copy_source = Some(src);
        self.clipboard_text = Arc::new(text);
        true
    }

    fn cut(&mut self) {
        if !self.copy() {
            return;
        }
        let (_, tab) = self.ui.ed();
        tab.editor.start_change();
        tab.editor.delete_selection();
        let change = tab.editor.finish_change();
        self.after_change(change, true);
    }

    fn update_primary(&mut self) {
        let Some(text) = self.ui.tab().editor.copy_selection() else { return };
        if text.is_empty() {
            return;
        }
        let (Some(psm), Some(dev)) = (&self.psm, &self.primary_device) else { return };
        let src = psm.create_selection_source(&self.qh, MIMES);
        src.set_selection(dev, self.last_serial);
        self.primary_source = Some(src);
        self.primary_text = Arc::new(text);
    }

    /// Lê um pipe de dados (colar / arrastar) e entrega o conteúdo a `done`.
    fn read_pipe(&mut self, pipe: smithay_client_toolkit::data_device_manager::ReadPipe, kind: PasteKind, finish: Option<DragOffer>) {
        // SAFETY: só ajustamos flags do fd; ele continua sendo do pipe.
        unsafe {
            let fd = std::os::fd::AsRawFd::as_raw_fd(&pipe);
            let flags = libc::fcntl(fd, libc::F_GETFL);
            libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK);
        }
        let mut data: Vec<u8> = Vec::new();
        let _ = self.loop_handle.insert_source(pipe, move |_, pipe, app| {
            // SAFETY: não fechamos o arquivo; só lemos.
            let f: &mut File = unsafe { pipe.get_mut() };
            let mut buf = [0u8; 8192];
            loop {
                match f.read(&mut buf) {
                    Ok(0) => {
                        let bytes = std::mem::take(&mut data);
                        app.paste_done(bytes, kind);
                        if let Some(o) = &finish {
                            o.finish();
                        }
                        return PostAction::Remove;
                    }
                    Ok(n) => data.extend_from_slice(&buf[..n]),
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => return PostAction::Continue,
                    Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                    Err(_) => return PostAction::Remove,
                }
            }
        });
    }

    fn paste(&mut self, primary: bool) {
        let pick = |mimes: &[String]| -> Option<(String, PasteKind)> {
            if let Some(m) = IMAGE_MIMES.iter().find(|m| mimes.iter().any(|x| x == *m)) {
                return Some((m.to_string(), PasteKind::Image));
            }
            if mimes.iter().any(|x| x == "text/uri-list") {
                return Some(("text/uri-list".to_string(), PasteKind::Uris));
            }
            MIMES.iter().find(|m| mimes.iter().any(|x| x == *m)).map(|m| (m.to_string(), PasteKind::Text))
        };
        let got = if primary {
            let Some(offer) = self.primary_device.as_ref().and_then(|d| d.data().selection_offer()) else { return };
            let Some((mime, kind)) = offer.with_mime_types(pick) else { return };
            offer.receive(mime).ok().map(|p| (p, kind))
        } else {
            let Some(offer) = self.data_device.as_ref().and_then(|d| d.data().selection_offer()) else { return };
            let Some((mime, kind)) = offer.with_mime_types(pick) else { return };
            offer.receive(mime).ok().map(|p| (p, kind))
        };
        if let Some((pipe, kind)) = got {
            self.read_pipe(pipe, kind, None);
        }
    }

    // ---------- barras de rolagem ----------

    /// Clique numa barra de rolagem: na alça agarra; no trilho, pula para lá.
    fn bar_press(&mut self, px: i32, py: i32) -> bool {
        for (bar, vertical) in [(self.ui.hits.hbar, false), (self.ui.hits.vbar, true)] {
            let Some(b) = bar else { continue };
            if !Rect::new(b.track.x - 4, b.track.y - 4, b.track.w + 8, b.track.h + 8).contains(px, py) {
                continue;
            }
            let on_thumb = b.thumb.contains(px, py);
            let grab = match (on_thumb, vertical) {
                (true, true) => py - b.thumb.y,
                (true, false) => px - b.thumb.x,
                (false, true) => b.thumb.h / 2,
                (false, false) => b.thumb.w / 2,
            };
            let d = BarDrag { vertical, grab };
            self.ui.bar_drag = Some(d);
            self.bar_drag_to(d, px, py);
            return true;
        }
        false
    }

    fn bar_drag_to(&mut self, d: BarDrag, px: i32, py: i32) {
        let bar = if d.vertical { self.ui.hits.vbar } else { self.ui.hits.hbar };
        let Some(b) = bar else { return };
        let pos = b.pos_at(if d.vertical { py } else { px } - d.grab, d.vertical);
        let tab = self.ui.tab_mut();
        if d.vertical {
            tab.scroll_to_px(pos);
        } else {
            tab.hscroll = pos;
        }
        self.request_redraw();
    }

    // ---------- arrastar linhas pela alça ⠿ ----------

    fn line_drag_start(&mut self, line: usize) {
        let tab = self.ui.tab();
        // A linha leva junto o que está recuado sob ela (conteúdo de toggle, sub-itens).
        let b = tab.toggle_end(line);
        let (px, py) = self.phys();
        self.ui.line_drag = Some(LineDrag { a: line, b, target: None, bar: None, start: (px, py), moved: false });
        self.set_cursor_icon(CursorIcon::Grabbing);
        self.request_redraw();
    }

    /// Onde as linhas cairiam com o mouse em (px, py): (lacuna, recuo, barra).
    fn line_drop_target(&self, px: i32, py: i32) -> Option<(usize, usize, (i32, i32, i32))> {
        let d = self.ui.line_drag.as_ref()?;
        let (a, b) = (d.a, d.b);
        let tab = self.ui.tab();
        let rows = &self.ui.hits.line_rows;
        let n = tab.editor.with_buffer(|bf| bf.lines.len());
        let ws = |t: &str| t.len() - t.trim_start_matches([' ', '\t']).len();
        // Lacuna sob o mouse: antes da linha cuja metade de cima ele está, senão depois.
        let (gap, y) = {
            let mut pick = None;
            for &(l, top, bot, _) in rows {
                if py < (top + bot) / 2 {
                    pick = Some((l, top));
                    break;
                }
                // Toggle fechado: depois dele = depois do conteúdo escondido.
                let end = if matches!(tab.lines.get(l).map(|i| i.block), Some(Block::Toggle(false))) { tab.toggle_end(l) } else { l };
                pick = Some((end + 1, bot));
            }
            pick?
        };
        // Dentro das próprias linhas não dá; no mesmo lugar, só mudando o recuo.
        if (gap > a && gap <= b) || gap > n || (gap > 0 && tab.structural(gap) && tab.structural(gap - 1)) {
            return None;
        }
        let nonblank = |i: usize| !tab.line_text(i).trim().is_empty();
        let above = (0..gap).rev().find(|&k| (k < a || k > b) && nonblank(k));
        let below = (gap..n).find(|&k| (k < a || k > b) && nonblank(k));
        let (ox, _) = self.ui.hits.text_origin;
        let orig = ws(&tab.line_text(a));
        let moved_in_toggle = tab.toggle_parent(a).is_some();
        let indent = match above {
            // Logo abaixo do título de um toggle aberto: primeiro item dele.
            Some(h) if matches!(tab.lines.get(h).map(|i| i.block), Some(Block::Toggle(true))) => ws(&tab.line_text(h)) + 2,
            Some(k) => match tab.toggle_parent(k) {
                Some(h) => {
                    let inside = ws(&tab.line_text(h)) + 2;
                    // No meio do conteúdo: dentro. No fim: dentro se o mouse
                    // estiver sobre o texto, fora (no nível do título) se na margem.
                    if below.is_some_and(|j| tab.toggle_parent(j) == Some(h)) || px >= ox {
                        inside
                    } else {
                        ws(&tab.line_text(h))
                    }
                }
                None if moved_in_toggle => 0,
                None => orig,
            },
            None if moved_in_toggle => 0,
            None => orig,
        };
        if (gap == a || gap == b + 1) && indent == orig {
            return None;
        }
        // Barra: na altura da lacuna, começando no recuo em que as linhas caem.
        let fp = self.ui.font_px();
        let x = ox + (indent as f32 * fp * 0.28).round() as i32;
        let w = (tab.editor_size.0 as i32 - (x - ox)).max(self.ui.px(40.0));
        Some((gap, indent, (x, y, w)))
    }

    fn line_drag_motion(&mut self, px: i32, py: i32) {
        if let Some(d) = self.ui.line_drag.as_mut() {
            if (px - d.start.0).abs() + (py - d.start.1).abs() > 4 {
                d.moved = true;
            }
            if !d.moved {
                return;
            }
        }
        let t = self.line_drop_target(px, py);
        if let Some(d) = self.ui.line_drag.as_mut() {
            let target = t.map(|(g, i, _)| (g, i));
            let bar = t.map(|(.., b)| b);
            if d.target != target || d.bar != bar {
                d.target = target;
                d.bar = bar;
                self.request_redraw();
            }
        }
        self.set_cursor_icon(CursorIcon::Grabbing);
    }

    /// Solta: move as linhas `a..=b` para antes da lacuna, com o novo recuo.
    fn line_drag_drop(&mut self) {
        let Some(d) = self.ui.line_drag.take() else { return };
        self.request_redraw();
        if !d.moved {
            // Clique na alça sem arrastar: seleciona a linha (e o que está
            // recuado sob ela) e abre o menu de ações ao lado.
            let tab = self.ui.tab();
            let end = Cursor::new(d.b, tab.line_text(d.b).len());
            let (_, tab) = self.ui.ed();
            tab.editor.set_selection(Selection::Normal(Cursor::new(d.a, 0)));
            tab.editor.set_cursor(end);
            let grip = self.ui.hits.line_grip.map(|(r, _)| r).unwrap_or_default();
            self.open_ctx(grip.right(), grip.y);
            return;
        }
        let Some((gap, indent)) = d.target else { return };
        let (a, b) = (d.a, d.b);
        let tab = self.ui.tab();
        let n = tab.editor.with_buffer(|bf| bf.lines.len());
        let ws = |t: &str| t.len() - t.trim_start_matches([' ', '\t']).len();
        let texts: Vec<String> = (a..=b).map(|i| tab.line_text(i)).collect();
        let orig = ws(&texts[0]);
        let moved: Vec<String> = texts
            .iter()
            .map(|t| {
                if t.trim().is_empty() {
                    String::new()
                } else if indent >= orig {
                    format!("{}{t}", " ".repeat(indent - orig))
                } else {
                    t[ws(t).min(orig - indent)..].to_string()
                }
            })
            .collect();
        let block = moved.join("\n");
        let len = |i: usize| tab.line_text(i).len();
        let (prev_end, last_len) = (if a > 0 { len(a - 1) } else { 0 }, len(b));
        let gap_prev_len = if gap > 0 { len(gap - 1) } else { 0 };
        let (_, tab) = self.ui.ed();
        tab.editor.set_selection(Selection::None);
        tab.editor.start_change();
        let insert = |ed: &mut Editor<'static>| {
            if gap < n {
                ed.insert_at(Cursor::new(gap, 0), &format!("{block}\n"), None);
            } else {
                ed.insert_at(Cursor::new(n - 1, gap_prev_len), &format!("\n{block}"), None);
            }
        };
        let delete = |ed: &mut Editor<'static>| {
            if b + 1 < n {
                ed.delete_range(Cursor::new(a, 0), Cursor::new(b + 1, 0));
            } else {
                ed.delete_range(Cursor::new(a - 1, prev_end), Cursor::new(b, last_len));
            }
        };
        // A edição de baixo primeiro: a de cima não muda de lugar.
        if gap > b {
            insert(&mut tab.editor);
            delete(&mut tab.editor);
        } else {
            delete(&mut tab.editor);
            insert(&mut tab.editor);
        }
        let change = tab.editor.finish_change();
        let at = if gap > b { gap - (b - a + 1) } else { gap };
        tab.editor.set_cursor(Cursor::new(at, moved[0].len()));
        self.after_change(change, true);
    }

    /// Colar dentro de um toggle: as linhas seguintes à primeira recebem o
    /// recuo do conteúdo, para tudo (inclusive o que vem depois de linhas em
    /// branco) continuar dentro dele.
    fn indent_paste_for_toggle(&self, text: &str) -> String {
        let text = text.replace("\r\n", "\n").replace('\r', "\n");
        if !text.contains('\n') {
            return text;
        }
        let tab = self.ui.tab();
        let cur = tab.editor.cursor();
        let line = tab.line_text(cur.line);
        let ws = |t: &str| t.len() - t.trim_start_matches([' ', '\t']).len();
        let header = matches!(tab.lines.get(cur.line).map(|l| l.block), Some(Block::Toggle(true))) && cur.index == line.len();
        let indent = if header {
            format!("{}  ", &line[..ws(&line)])
        } else if tab.toggle_parent(cur.line).is_some() {
            line[..ws(&line)].to_string()
        } else {
            return text;
        };
        let parts: Vec<&str> = text.split('\n').collect();
        // Recuo que o próprio trecho copiado já traz: sai antes do novo.
        let first = parts[0];
        let rest_min = parts[1..].iter().filter(|l| !l.trim().is_empty()).map(|l| ws(l)).min().unwrap_or(0);
        let structured = first.trim_start().starts_with(md::TOGGLE_OPEN) || first.trim_start().starts_with(md::TOGGLE_CLOSED) || md::list_continuation(first.trim_start()).is_some();
        let base = if ws(first) > 0 { ws(first) } else if structured { 0 } else { rest_min };
        let mut out = String::with_capacity(text.len() + parts.len() * indent.len());
        // Já há recuo antes do cursor: o recuo da primeira linha copiada sai.
        out.push_str(if cur.index >= ws(&line) { first.trim_start_matches([' ', '\t']) } else { first });
        let n = parts.len();
        for (k, l) in parts[1..].iter().enumerate() {
            out.push('\n');
            let last = k + 2 == n;
            if l.trim().is_empty() && !last {
                continue;
            }
            out.push_str(&indent);
            out.push_str(&l[ws(l).min(base)..]);
        }
        out
    }

    fn paste_done(&mut self, bytes: Vec<u8>, kind: PasteKind) {
        match kind {
            PasteKind::Text if self.ui.picker.is_some() => {
                let text = String::from_utf8_lossy(&bytes).into_owned();
                if let Some(pk) = self.ui.picker.as_mut() {
                    pk.set_typed(&text);
                }
                self.update_preview();
                self.request_redraw();
            }
            PasteKind::Text => {
                let text = String::from_utf8_lossy(&bytes).into_owned();
                let text = self.indent_paste_for_toggle(&text);
                self.insert_text(&text);
            }
            PasteKind::Image => {
                if let Some(rel) = img::import(&bytes, &self.ui.store.images_dir, &store::stamp()) {
                    self.insert_image_line(&rel);
                } else {
                    self.ui.tab_mut().status = "imagem não reconhecida (PNG, JPEG ou WebP)".to_string();
                    self.request_redraw();
                }
            }
            PasteKind::Uris => {
                let text = String::from_utf8_lossy(&bytes).into_owned();
                let mut others = Vec::new();
                for line in text.lines().map(str::trim).filter(|l| !l.is_empty() && !l.starts_with('#')) {
                    let path = img::percent_decode(line.strip_prefix("file://").unwrap_or(line));
                    if img::is_image_path(&path) {
                        if let Some(rel) = std::fs::read(&path).ok().and_then(|b| img::import(&b, &self.ui.store.images_dir, &store::stamp())) {
                            self.insert_image_line(&rel);
                            continue;
                        }
                    }
                    others.push(path);
                }
                if !others.is_empty() {
                    self.insert_text(&others.join("\n"));
                }
            }
        }
    }

    /// Insere `![](rel)` numa linha própria e deixa o cursor na linha seguinte.
    /// Insere a imagem no ponto do cursor (em linha: pode ficar no meio do texto).
    fn insert_image_line(&mut self, rel: &str) {
        self.ui.images.forget(rel);
        self.insert_text(&format!("![]({rel})"));
    }

    // ---------- imagens: selecionar, mover, redimensionar ----------

    /// Borda de imagem sob o mouse: (índice do hit, (sx, sy)). Qualquer lado
    /// redimensiona; nos cantos valem os dois eixos.
    fn image_edge_at(&self, px: i32, py: i32) -> Option<(usize, (i8, i8))> {
        let r = self.ui.px(IMG_EDGE).max(2);
        self.ui.hits.images.iter().enumerate().find_map(|(i, h)| {
            let (l, rt, t, b) = (h.rect.x, h.rect.right(), h.rect.y, h.rect.bottom());
            if px < l - r || px > rt + r || py < t - r || py > b + r {
                return None;
            }
            // Imagens pequenas: a faixa nunca come mais de um terço do lado.
            let rx = r.min(h.rect.w / 3).max(1);
            let ry = r.min(h.rect.h / 3).max(1);
            let sx = if px <= l + rx { -1 } else if px >= rt - rx { 1 } else { 0 };
            let sy = if py <= t + ry { -1 } else if py >= b - ry { 1 } else { 0 };
            (sx != 0 || sy != 0).then_some((i, (sx, sy)))
        })
    }

    /// Miolo da imagem sob o mouse (fora das bordas): clique seleciona, arraste move.
    fn image_body_at(&self, px: i32, py: i32) -> Option<usize> {
        if self.image_edge_at(px, py).is_some() {
            return None;
        }
        self.ui.hits.images.iter().position(|h| h.rect.contains(px, py))
    }

    fn edge_icon(edge: (i8, i8)) -> CursorIcon {
        match edge {
            (0, _) => CursorIcon::NsResize,
            (_, 0) => CursorIcon::EwResize,
            (sx, sy) if sx == sy => CursorIcon::NwseResize,
            _ => CursorIcon::NeswResize,
        }
    }

    /// Imagem (carregada) cujo marcador contém `c` por dentro: (início, fim).
    fn image_around(&self, c: Cursor) -> Option<(usize, usize)> {
        self.ui
            .tab()
            .inline_imgs
            .iter()
            .find(|im| im.line == c.line && c.index > im.start && c.index < im.end)
            .map(|im| (im.start, im.end))
    }

    /// ↑/↓ dentro de um trecho de texto com várias linhas numa faixa de imagem.
    fn row_vertical(&mut self, down: bool, c: Cursor) -> bool {
        let tab = self.ui.tab();
        let Some(row) = tab.img_rows.iter().find(|r| r.line == c.line) else { return false };
        let Some(seg) = row.segs.iter().find(|s| c.index >= s.start && c.index <= s.end) else { return false };
        let Some((x, y)) = seg.buffer.cursor_position(&Cursor::new(0, c.index - seg.start)) else { return false };
        let runs: Vec<(f32, f32)> = seg.buffer.layout_runs().map(|r| (r.line_top, r.line_height)).collect();
        let y = y as f32;
        let Some(ri) = runs.iter().position(|&(t, h)| y >= t - 0.5 && y < t + h) else { return false };
        let target = if down { ri + 1 } else if ri > 0 { ri - 1 } else { return false };
        let Some(&(t, h)) = runs.get(target) else { return false };
        let Some(hit) = seg.buffer.hit(x as f32, t + h / 2.0) else { return false };
        let idx = seg.start + hit.index.min(seg.end - seg.start);
        self.ui.tab_mut().editor.set_cursor(Cursor::new(c.line, idx));
        true
    }

    /// Põe o cursor na linha `line` na coluna visual `x` (na primeira faixa
    /// visual vindo de cima, na última vindo de baixo).
    fn place_at_x(&mut self, line: usize, x: f32, from_above: bool) {
        let tab = self.ui.tab();
        let c = if let Some(row) = tab.img_rows.iter().find(|r| r.line == line) {
            let Some(seg) = row.segs.iter().find(|s| x < s.hit_end).or(row.segs.last()) else { return };
            let runs: Vec<(f32, f32)> = seg.buffer.layout_runs().map(|r| (r.line_top, r.line_height)).collect();
            let run = if from_above { runs.first() } else { runs.last() };
            let Some(&(t, h)) = run else { return };
            let idx = seg.buffer.hit((x - seg.x).max(0.0), t + h / 2.0).map(|c| c.index).unwrap_or(0);
            Cursor::new(line, seg.start + idx.min(seg.end - seg.start))
        } else {
            let hit = tab.editor.with_buffer(|b| {
                let runs: Vec<_> = b.layout_runs().filter(|r| r.line_i == line).map(|r| (r.line_top, r.line_height)).collect();
                let &(t, h) = if from_above { runs.first() } else { runs.last() }?;
                b.hit(x, t + h / 2.0)
            });
            match hit {
                Some(c) if c.line == line => c,
                _ => return,
            }
        };
        self.ui.tab_mut().editor.set_cursor(c);
    }

    /// O marcador da imagem é um caractere só: o cursor nunca fica dentro dele.
    fn snap_out_of_image(&mut self, forward: bool) {
        let c = self.ui.tab().editor.cursor();
        if let Some((start, end)) = self.image_around(c) {
            let idx = if forward { end } else { start };
            self.ui.tab_mut().editor.set_cursor(Cursor::new(c.line, idx));
        }
    }

    /// Clique no miolo da imagem: seleciona e põe o cursor logo depois dela.
    fn select_image(&mut self, line: usize, start: usize, end: usize) {
        let tab = self.ui.tab_mut();
        tab.editor.set_selection(Selection::None);
        tab.editor.set_cursor(Cursor::new(line, end));
        self.ui.img_sel = Some((line, start));
        self.wake_cursor();
        self.after_input();
        self.request_redraw();
    }

    /// Apaga a imagem inteira (marcador) e deixa o cursor no lugar dela.
    fn delete_image(&mut self, line: usize, start: usize, end: usize) {
        self.ui.img_sel = None;
        let (_, tab) = self.ui.ed();
        tab.editor.set_selection(Selection::None);
        tab.editor.start_change();
        tab.editor.delete_range(Cursor::new(line, start), Cursor::new(line, end));
        let change = tab.editor.finish_change();
        tab.editor.set_cursor(Cursor::new(line, start));
        self.after_change(change, true);
    }

    /// Linha que pode receber uma imagem arrastada (texto comum, fora de
    /// colunas, tabelas, código e dobras).
    fn droppable(&self, line: usize) -> bool {
        self.ui.tab().lines.get(line).is_some_and(|l| {
            l.col.is_none()
                && !l.folded
                && !l.skip_cursor()
                && !matches!(l.block, Block::Table | Block::TableSep | Block::ColStart | Block::ColSep | Block::ColEnd | Block::Fence | Block::Code | Block::Space)
        })
    }

    /// Arraste do miolo: depois do limiar, calcula onde a imagem cairia e
    /// mostra a prévia ali. Nada muda no texto até soltar.
    fn image_move_motion(&mut self, px: i32, py: i32) {
        let Some(mv) = &self.img_move else { return };
        let slop = self.ui.px(DRAG_SLOP);
        if !mv.active && (px - mv.x0).abs() <= slop && (py - mv.y0).abs() <= slop {
            return;
        }
        let (line, start, end) = (mv.line, mv.start, mv.end);
        if let Some(mv) = self.img_move.as_mut() {
            mv.active = true;
        }
        self.set_cursor_icon(CursorIcon::Grabbing);
        let (x, y) = self.editor_coords(px, py);
        let hit = self.seg_hit(px, py).or_else(|| self.ui.tab().editor.with_buffer(|b| b.hit(x as f32, y as f32)));
        let target = hit.filter(|c| self.droppable(c.line)).map(|c| {
            // Nunca dentro de outra imagem: cai logo depois dela.
            match self.image_around(c) {
                Some((_, e)) => Cursor::new(c.line, e),
                None => c,
            }
        });
        // Soltar na própria posição não faz nada.
        let target = target.filter(|c| !(c.line == line && c.index >= start && c.index <= end));
        let im = self.ui.tab().inline_imgs.iter().find(|im| im.line == line && im.start == start).map(|im| (im.path.clone(), im.w));
        self.ui.img_ghost = match (target, im) {
            (Some(target), Some((path, w))) => Some(ImgGhost { path, w, target }),
            _ => None,
        };
        self.request_redraw();
    }

    /// Solta a imagem arrastada: move o marcador para o ponto da prévia
    /// (um passo de desfazer). A linha de origem some se ficar vazia.
    fn image_move_drop(&mut self) {
        let Some(mv) = self.img_move.take() else { return };
        let Some(ghost) = self.ui.img_ghost.take() else {
            self.request_redraw();
            return;
        };
        if !mv.active {
            return;
        }
        let (line, start, end, to) = (mv.line, mv.start, mv.end, ghost.target);
        let markup = self.ui.tab().line_text(line).get(start..end).map(str::to_string);
        let Some(markup) = markup else { return };
        let len = markup.len();
        let remove_line = |tab: &mut Page, l: usize| {
            // Linha que só tinha a imagem: some inteira.
            if !tab.line_text(l).trim().is_empty() {
                return false;
            }
            let n = tab.editor.with_buffer(|b| b.lines.len());
            if l + 1 < n {
                tab.editor.delete_range(Cursor::new(l, 0), Cursor::new(l + 1, 0));
            } else if l > 0 {
                let prev = tab.line_text(l - 1).len();
                tab.editor.delete_range(Cursor::new(l - 1, prev), Cursor::new(l, tab.line_text(l).len()));
            } else {
                return false;
            }
            true
        };
        let (_, tab) = self.ui.ed();
        tab.editor.set_selection(Selection::None);
        tab.editor.start_change();
        let later = to.line > line || (to.line == line && to.index >= end);
        let new_pos;
        if later {
            // Insere primeiro (as posições de origem não mudam), depois remove.
            tab.editor.insert_at(to, &markup, None);
            tab.editor.delete_range(Cursor::new(line, start), Cursor::new(line, end));
            let mut at = to;
            if to.line == line {
                at.index -= len;
            } else if remove_line(tab, line) {
                at.line -= 1;
            }
            new_pos = at;
        } else {
            // Remove primeiro (o destino vem antes e não se desloca).
            tab.editor.delete_range(Cursor::new(line, start), Cursor::new(line, end));
            if to.line != line {
                remove_line(tab, line);
            }
            tab.editor.insert_at(to, &markup, None);
            new_pos = to;
        }
        let change = tab.editor.finish_change();
        tab.editor.set_cursor(Cursor::new(new_pos.line, new_pos.index + len));
        self.after_change(change, true);
        self.ui.img_sel = Some((new_pos.line, new_pos.index));
        self.after_input();
        self.request_redraw();
    }

    /// Reescreve o marcador `![alt](caminho =Wx)` da imagem com a largura nova.
    fn set_image_width(&mut self, line: usize, start: usize, end: usize, w: u32) -> Option<usize> {
        let text = self.ui.tab().line_text(line);
        let markup = text.get(start..end)?;
        let (_, alt, path, _) = md::parse_image(markup)?;
        let new = format!("![{alt}]({path} ={w}x)");
        let (_, tab) = self.ui.ed();
        tab.editor.set_selection(Selection::None);
        tab.editor.start_change();
        tab.editor.delete_range(Cursor::new(line, start), Cursor::new(line, end));
        tab.editor.set_cursor(Cursor::new(line, start));
        tab.editor.insert_string(&new, None);
        let change = tab.editor.finish_change();
        let new_end = start + new.len();
        tab.editor.set_cursor(Cursor::new(line, new_end));
        self.after_change(change, false);
        Some(new_end)
    }

    /// Grava as larguras (px) do bloco como porcentagens na linha `:::`
    /// de abertura; larguras praticamente iguais voltam a `:::` puro.
    fn set_col_widths(&mut self, line: usize, w: &[f32], base: f32) {
        let base = base.max(1.0);
        let mut pct: Vec<i32> = w.iter().map(|x| (x / base * 100.0).round().max(1.0) as i32).collect();
        let total = (w.iter().sum::<f32>() / base * 100.0).round() as i32;
        let diff = total - pct.iter().sum::<i32>();
        if let Some(m) = (0..pct.len()).max_by_key(|&i| pct[i]) {
            pct[m] += diff;
        }
        let equal = (total - 100).abs() <= 1 && pct.iter().max().zip(pct.iter().min()).is_some_and(|(a, b)| a - b <= 1);
        let new = if equal { ":::".to_string() } else { format!("::: {}", pct.iter().map(i32::to_string).collect::<Vec<_>>().join(" ")) };
        let tab = self.ui.tab();
        if tab.line_text(line).trim() == new || md::col_fence(&tab.line_text(line)).is_none() {
            return;
        }
        let (_, tab) = self.ui.ed();
        let cur = tab.editor.cursor();
        let sel = tab.editor.selection();
        tab.editor.start_change();
        Self::replace_line(tab, line, &new);
        let change = tab.editor.finish_change();
        tab.editor.set_cursor(cur);
        tab.editor.set_selection(sel);
        self.after_change(change, false);
    }

    fn col_drag_motion(&mut self, px: i32) {
        let Some(d) = &self.ui.col_drag else { return };
        let dx = (px - d.x0) as f32;
        let mut w = d.w0.clone();
        let n = w.len();
        if d.ci >= n {
            // Borda direita: só a última coluna muda, até a margem direita.
            let others: f32 = w[..n - 1].iter().sum();
            w[n - 1] = (d.w0[n - 1] + dx).clamp(COL_MIN_W, (d.max - others).max(COL_MIN_W));
        } else {
            let (a, b) = (d.ci - 1, d.ci);
            let pair = d.w0[a] + d.w0[b];
            let min = COL_MIN_W.min(pair / 2.0);
            let left = (d.w0[a] + dx).clamp(min, pair - min);
            w[a] = left;
            w[b] = pair - left;
        }
        let (line, base) = (d.line, d.base);
        self.set_col_widths(line, &w, base);
        self.request_redraw();
    }

    fn image_drag_motion(&mut self, px: i32, py: i32) {
        let Some(d) = &self.img_drag else { return };
        let (sx, sy) = (d.edge.0 as i32, d.edge.1 as i32);
        // Lados e cantos mudam a largura pelo eixo x; topo e fundo, pela
        // altura (a proporção da imagem é mantida).
        let target = if sx != 0 {
            d.w0 + sx * (px - d.x0)
        } else {
            let h = d.h0 + sy * (py - d.y0);
            (h as i64 * d.w0 as i64 / d.h0.max(1) as i64) as i32
        };
        let max_w = self.ui.tab().wide_w.max(IMG_MIN_W as f32) as i32;
        let w = target.clamp(IMG_MIN_W as i32, max_w) as u32;
        let cur_w = self.ui.tab().inline_imgs.iter().find(|im| im.line == d.line && im.start == d.start).map(|im| im.w);
        if cur_w == Some(w) {
            return;
        }
        let (line, start, end) = (d.line, d.start, d.end);
        if let Some(new_end) = self.set_image_width(line, start, end, w) {
            if let Some(d) = self.img_drag.as_mut() {
                d.end = new_end;
            }
        }
    }

    // ---------- teclado ----------

    fn on_key(&mut self, ev: &KeyEvent) {
        let m = self.modifiers;
        let sym = ev.keysym;
        let plain = !(m.ctrl || m.alt || m.logo);

        // Dead keys / compose (ex.: ´ + a = á).
        if plain {
            if let Some(cs) = &mut self.compose {
                if cs.feed(sym) == xkb::compose::FeedResult::Accepted {
                    match cs.status() {
                        xkb::compose::Status::Composing => return,
                        xkb::compose::Status::Composed => {
                            let s = cs.utf8();
                            cs.reset();
                            if let Some(s) = s {
                                if self.ui.list_open {
                                    self.ui.query.push_str(&s);
                                    self.ui.refilter();
                                    self.request_redraw();
                                } else {
                                    self.insert_text(&s);
                                }
                            }
                            return;
                        }
                        xkb::compose::Status::Cancelled => {
                            cs.reset();
                            return;
                        }
                        xkb::compose::Status::Nothing => {}
                    }
                }
            }
        }

        if self.ui.list_open {
            self.on_key_list(ev);
            return;
        }
        if self.ui.draw_ed.is_some() && self.draw_key(ev) {
            return;
        }

        let ch = sym.key_char().map(|c| c.to_ascii_lowercase());
        // Dígito físico (independe de layout/Shift): evdev KEY_1..KEY_9 = 2..10, KEY_0 = 11.
        let digit = match ev.raw_code {
            2..=10 => Some((ev.raw_code - 1) as u8),
            11 => Some(0),
            _ => ch.filter(|c| c.is_ascii_digit()).map(|c| c as u8 - b'0'),
        };

        if self.ui.ctx.is_some() {
            if !sym.is_modifier_key() {
                self.ctx_key(ev);
            }
            return;
        }

        if self.ui.slash.is_some() && !m.ctrl && !m.alt {
            match sym {
                Keysym::Escape => {
                    self.ui.slash = None;
                    self.request_redraw();
                    return;
                }
                Keysym::Up => {
                    let n = self.ui.slash_matches().len().max(1);
                    if let Some(sl) = self.ui.slash.as_mut() {
                        sl.sel = (sl.sel + n - 1) % n;
                    }
                    self.request_redraw();
                    return;
                }
                Keysym::Down | Keysym::Tab => {
                    let n = self.ui.slash_matches().len().max(1);
                    if let Some(sl) = self.ui.slash.as_mut() {
                        sl.sel = (sl.sel + 1) % n;
                    }
                    self.request_redraw();
                    return;
                }
                Keysym::Return | Keysym::KP_Enter => {
                    self.slash_apply();
                    return;
                }
                _ => {}
            }
        }

        if self.ui.glyphs.is_some() {
            self.glyph_key(sym, ch, &m);
            return;
        }

        if self.ui.picker.is_some() {
            self.picker_key(sym, ch, digit, &m);
            return;
        }

        if !sym.is_modifier_key() {
            if let Some((line, start)) = self.ui.img_sel.take() {
                self.request_redraw();
                let im = self.ui.tab().inline_imgs.iter().find(|im| im.line == line && im.start == start).map(|im| im.end);
                match (sym, im) {
                    (Keysym::Escape, _) => return,
                    (Keysym::BackSpace | Keysym::Delete | Keysym::KP_Delete, Some(end)) if !(m.ctrl || m.alt) => {
                        self.delete_image(line, start, end);
                        return;
                    }
                    _ => {}
                }
            }
        }

        if m.ctrl && m.shift && !m.alt {
            let handled = match (digit, ch) {
                (Some(0), _) => { self.set_prefix(None); true }
                (Some(n @ 1..=6), _) => { self.set_prefix(Some(md::Prefix::Heading(n))); true }
                (Some(7), _) => { self.set_prefix(Some(md::Prefix::Numbered)); true }
                (Some(8), _) => { self.set_prefix(Some(md::Prefix::Bullet)); true }
                (Some(9), _) => { self.set_prefix(Some(md::Prefix::Task)); true }
                (_, Some('q')) => { self.set_prefix(Some(md::Prefix::Quote)); true }
                (_, Some('t')) => { self.insert_table(); true }
                (_, Some('s')) => { self.wrap_selection("~~", "~~"); true }
                (_, Some('c')) => {
                    self.open_picker();
                    true
                }
                (_, Some('b')) => {
                    self.open_bg_picker();
                    true
                }
                (_, Some('k')) => { self.delete_line(); true }
                (_, Some('n')) => { self.duplicate_note(); true }
                (_, Some('e')) => { self.open_glyphs(GlyphKind::Emoji); true }
                (_, Some('i')) => { self.open_glyphs(GlyphKind::Symbol); true }
                _ => match sym {
                    Keysym::Up => { self.move_line(-1); true }
                    Keysym::Down => { self.move_line(1); true }
                    _ => false,
                },
            };
            if handled {
                self.after_input();
                return;
            }
        }
        if m.ctrl && !m.alt {
            match (ch, sym) {
                (Some('b'), _) => self.wrap_selection("**", "**"),
                (Some('i'), _) => self.wrap_selection("*", "*"),
                (Some('e'), _) => self.wrap_selection("`", "`"),
                (Some('k'), _) if !m.shift => self.wrap_selection("[", "](https://)"),
                (Some('d'), _) if !m.shift => self.duplicate_line(),
                (_, Keysym::Up) => self.motion(Motion::ParagraphStart, m.shift),
                (_, Keysym::Down) => self.motion(Motion::ParagraphEnd, m.shift),
                (Some('n'), _) | (Some('t'), _) => self.new_note(),
                (Some('.'), _) | (_, Keysym::period) => self.open_glyphs(GlyphKind::Emoji),
                (Some(','), _) | (_, Keysym::comma) => self.open_glyphs(GlyphKind::Symbol),
                (Some('s'), _) => {
                    self.flush();
                    self.request_redraw();
                }
                (Some('l'), _) | (Some('o'), _) | (Some('k'), _) => self.toggle_list(),
                (Some('z'), _) if m.shift => self.redo(),
                (Some('z'), _) => self.undo(),
                (Some('y'), _) => self.redo(),
                (Some('w'), _) => {
                    let i = self.ui.active;
                    self.close_tab(i);
                }
                (Some('q'), _) => self.exit = true,
                (Some('d'), _) if m.shift => self.trash_current(),
                (Some('c'), _) => {
                    self.copy();
                }
                (Some('x'), _) => self.cut(),
                (Some('v'), _) => self.paste(false),
                (Some('a'), _) => self.select_all(),
                (Some('='), _) | (Some('+'), _) => self.zoom_by(1),
                (Some('-'), _) if !m.shift => self.toggle_full_rule(),
                (Some('-'), _) | (Some('_'), _) => self.zoom_by(-1),
                (Some('0'), _) => self.zoom_by(0),
                (Some(d @ '1'..='9'), _) => self.switch_tab(d as usize - '1' as usize),
                (_, Keysym::KP_Add) => self.zoom_by(1),
                (_, Keysym::KP_Subtract) => self.zoom_by(-1),
                (_, Keysym::Tab) => self.cycle_tab(1),
                (_, Keysym::ISO_Left_Tab) => self.cycle_tab(-1),
                (_, Keysym::Page_Down) => self.cycle_tab(1),
                (_, Keysym::Page_Up) => self.cycle_tab(-1),
                (_, Keysym::Return) | (_, Keysym::KP_Enter) => self.toggle_task_line(),
                (_, Keysym::Left) => self.motion(Motion::LeftWord, m.shift),
                (_, Keysym::Right) => self.motion(Motion::RightWord, m.shift),
                (_, Keysym::Home) => self.motion(Motion::BufferStart, m.shift),
                (_, Keysym::End) => self.motion(Motion::BufferEnd, m.shift),
                (_, Keysym::BackSpace) => self.delete_word(true),
                (_, Keysym::Delete) => self.delete_word(false),
                _ => {}
            }
            self.after_input();
            return;
        }
        if m.alt && !m.logo {
            let cur = self.ui.tab().cur;
            match sym {
                Keysym::Up => self.move_line(-1),
                Keysym::Down => self.move_line(1),
                // Alt+←/→: página anterior/seguinte; Ctrl+Alt+N: página nova.
                Keysym::Left if cur > 0 => self.go_page(cur - 1),
                Keysym::Right => self.go_page(cur + 1),
                _ if matches!(ch, Some('1'..='9')) && !m.ctrl => self.go_page(ch.unwrap() as usize - '1' as usize),
                _ if m.ctrl && ch == Some('n') => self.new_page(false),
                _ => {}
            }
            self.after_input();
            return;
        }
        if m.logo {
            return;
        }
        match sym {
            // Esc: primeiro limpa a seleção; sem seleção, sai.
            Keysym::Escape => {
                if self.ui.tab().editor.selection() != Selection::None {
                    self.ui.tab_mut().editor.set_selection(Selection::None);
                    self.request_redraw();
                } else {
                    self.exit = true;
                }
            }
            // Shift+Enter: quebra de linha simples (sem continuar listas).
            Keysym::Return | Keysym::KP_Enter if m.shift => self.soft_enter(),
            Keysym::Return | Keysym::KP_Enter => self.smart_enter(),
            Keysym::BackSpace => self.smart_backspace(),
            Keysym::Delete | Keysym::KP_Delete => self.smart_delete(),
            Keysym::Tab => {
                if !self.table_tab(false) {
                    self.edit(Action::Indent, true);
                }
            }
            Keysym::ISO_Left_Tab => {
                if !self.table_tab(true) {
                    self.edit(Action::Unindent, true);
                }
            }
            Keysym::Left => self.motion(Motion::Left, m.shift),
            Keysym::Right => self.motion(Motion::Right, m.shift),
            Keysym::Up => self.motion(Motion::Up, m.shift),
            Keysym::Down => self.motion(Motion::Down, m.shift),
            Keysym::Home => self.motion(Motion::Home, m.shift),
            Keysym::End => self.motion(Motion::End, m.shift),
            Keysym::Page_Up => self.motion(Motion::PageUp, m.shift),
            Keysym::Page_Down => self.motion(Motion::PageDown, m.shift),
            _ => {
                if let Some(t) = &ev.utf8 {
                    if !t.is_empty() && !t.chars().any(char::is_control) {
                        let open_slash = t == "/" && {
                            let tab = self.ui.tab();
                            let cur = tab.editor.cursor();
                            let line = tab.line_text(cur.line);
                            line[..cur.index.min(line.len())].trim().is_empty()
                        };
                        let cur = self.ui.tab().editor.cursor();
                        self.insert_text(t);
                        if open_slash {
                            self.ui.slash = Some(Slash { line: cur.line, start: cur.index, sel: 0 });
                        }
                    }
                }
            }
        }
        // Menu `/` fecha se o cursor saiu da consulta.
        if let Some(sl) = &self.ui.slash {
            let cur = self.ui.tab().editor.cursor();
            let text = self.ui.tab().line_text(sl.line);
            if cur.line != sl.line || cur.index <= sl.start || text.as_bytes().get(sl.start) != Some(&b'/') {
                self.ui.slash = None;
            }
        }
        self.after_input();
    }

    fn on_key_list(&mut self, ev: &KeyEvent) {
        let m = self.modifiers;
        let sym = ev.keysym;
        let ch = sym.key_char().map(|c| c.to_ascii_lowercase());
        if m.ctrl {
            match ch {
                Some('l') | Some('o') | Some('k') => self.toggle_list(),
                Some('n') | Some('t') => {
                    self.ui.list_open = false;
                    self.new_note();
                }
                Some('q') => self.exit = true,
                _ => {}
            }
            return;
        }
        match sym {
            Keysym::Escape => self.toggle_list(),
            Keysym::Up => self.ui.list_move(-1),
            Keysym::Down | Keysym::Tab => self.ui.list_move(1),
            Keysym::Page_Up => self.ui.list_move(-8),
            Keysym::Page_Down => self.ui.list_move(8),
            Keysym::Home => self.ui.list_sel = 0,
            Keysym::End => self.ui.list_sel = self.ui.filtered.len().saturating_sub(1),
            Keysym::Return | Keysym::KP_Enter => {
                if let Some(p) = self.ui.selected_note_path() {
                    self.ui.list_open = false;
                    self.open_note(p);
                }
            }
            Keysym::BackSpace => {
                self.ui.query.pop();
                self.ui.refilter();
            }
            _ => {
                if let Some(t) = &ev.utf8 {
                    if !t.is_empty() && !t.chars().any(char::is_control) {
                        self.ui.query.push_str(t);
                        self.ui.refilter();
                    }
                }
            }
        }
        self.request_redraw();
    }

    fn toggle_list(&mut self) {
        if self.ui.list_open {
            self.ui.list_open = false;
            self.wake_cursor();
        } else {
            self.flush();
            self.ui.open_list();
            let previews: String = self.ui.notes.iter().map(|n| format!("{} {}\n", n.title, n.preview)).collect();
            self.ensure_fonts(&previews);
        }
        self.request_redraw();
    }

    // ---------- mouse ----------

    fn set_cursor_icon(&mut self, icon: CursorIcon) {
        if icon == self.cursor_icon {
            return;
        }
        self.cursor_icon = icon;
        if let Some(p) = &self.pointer {
            let _ = p.set_cursor(&self.conn, icon);
        }
    }

    fn phys(&self) -> (i32, i32) {
        let s = self.ui.scale.max(1) as f64;
        ((self.pointer_pos.0 * s) as i32, (self.pointer_pos.1 * s) as i32)
    }

    fn clickable_rects(&self) -> Vec<Rect> {
        let h = &self.ui.hits;
        let mut v = vec![h.list_btn, h.new_btn, h.trash_btn, h.close_btn];
        v.extend(h.tabs.iter().map(|(r, _)| *r));
        v.extend(h.tab_closes.iter().map(|(r, _)| *r));
        v.extend(h.checkboxes.iter().map(|(r, _, _)| *r));
        v.extend(h.timers.iter().map(|(r, _)| *r));
        v.extend(h.toggles.iter().map(|(r, _, _)| *r));
        if self.ui.list_open {
            v.extend(h.rows.iter().map(|(r, _)| *r));
        }
        v
    }

    /// Qual controle da roda está em (px, py), se algum.
    fn picker_part_at(&self, px: i32, py: i32) -> Option<PickPart> {
        let pk = self.ui.picker.as_ref()?;
        let (cx, cy) = pk.center;
        let d = ((px - cx) as f32).hypot((py - cy) as f32);
        let bar = pk.bar;
        let ab = pk.alpha_bar;
        if d <= pk.radius as f32 + 2.0 {
            Some(PickPart::Wheel)
        } else if Rect::new(bar.x - 4, bar.y - 4, bar.w + 8, bar.h + 8).contains(px, py) {
            Some(PickPart::Bright)
        } else if ab.w > 0 && Rect::new(ab.x - 4, ab.y - 4, ab.w + 8, ab.h + 8).contains(px, py) {
            Some(PickPart::Alpha)
        } else {
            None
        }
    }

    /// Ajusta o controle `part` pela posição do mouse (fora dele, o valor
    /// fica no limite: dá para arrastar além da borda).
    fn picker_set(&mut self, part: PickPart, px: i32, py: i32) {
        let Some(pk) = self.ui.picker.as_mut() else { return };
        match part {
            PickPart::Wheel => {
                let (cx, cy) = pk.center;
                let (dx, dy) = ((px - cx) as f32, (py - cy) as f32);
                pk.h = dy.atan2(dx).to_degrees().rem_euclid(360.0);
                pk.s = (dx.hypot(dy) / pk.radius as f32).min(1.0);
            }
            PickPart::Bright => pk.v = (1.0 - (py - pk.bar.y) as f32 / pk.bar.h as f32).clamp(0.0, 1.0),
            PickPart::Alpha => pk.a = (1.0 - (py - pk.alpha_bar.y) as f32 / pk.alpha_bar.h as f32).clamp(0.0, 1.0),
        }
        pk.typed = None;
        self.update_preview();
        self.request_redraw();
    }

    /// Clique com a roda aberta: OK aplica, Cancelar desfaz, roda e barras
    /// começam um arraste, fora do painel aplica.
    fn picker_press(&mut self, px: i32, py: i32) {
        let Some(pk) = self.ui.picker.as_ref() else { return };
        let (ok, cancel, panel, hex_box) = (pk.ok_btn, pk.cancel_btn, pk.panel, pk.hex_box);
        if hex_box.contains(px, py) {
            if let Some(pk) = self.ui.picker.as_mut() {
                if pk.typed.is_some() && pk.typed_all {
                    pk.typed_all = false;
                } else {
                    pk.focus_hex();
                }
            }
            self.request_redraw();
        } else if ok.contains(px, py) {
            self.apply_picker();
        } else if cancel.contains(px, py) {
            self.close_picker();
        } else if let Some(part) = self.picker_part_at(px, py) {
            if let Some(pk) = self.ui.picker.as_mut() {
                pk.drag = Some(part);
            }
            self.picker_set(part, px, py);
        } else if !panel.contains(px, py) {
            self.apply_picker();
        }
    }

    fn on_pointer_motion(&mut self) {
        let (px, py) = self.phys();
        if let Some(g) = self.ui.glyphs.as_mut() {
            self.ui.hover = (px, py);
            if let Some(&(_, fi)) = g.cells.iter().find(|(r, _)| r.contains(px, py)) {
                g.sel = fi;
            }
            self.set_cursor_icon(CursorIcon::Default);
            self.request_redraw();
            return;
        }
        if let Some(pk) = self.ui.picker.as_ref() {
            self.ui.hover = (px, py);
            let drag = pk.drag;
            let hot = if pk.ok_btn.contains(px, py) { 1 } else if pk.cancel_btn.contains(px, py) { 2 } else if pk.hex_box.contains(px, py) { 3 } else { 0 };
            match drag {
                Some(part) => self.picker_set(part, px, py),
                None => {
                    let icon = if hot == 3 { CursorIcon::Text } else if hot > 0 { CursorIcon::Pointer } else if self.picker_part_at(px, py).is_some() { CursorIcon::Crosshair } else { CursorIcon::Default };
                    self.set_cursor_icon(icon);
                    // Passar o mouse não muda a cor; só o realce dos botões.
                    if let Some(pk) = self.ui.picker.as_mut().filter(|pk| pk.hot != hot) {
                        pk.hot = hot;
                        self.request_redraw();
                    }
                }
            }
            return;
        }
        if let Some(c) = self.ui.ctx.as_mut() {
            self.ui.hover = (px, py);
            if let Some(&(_, vi)) = c.rows.iter().find(|(r, _)| r.contains(px, py)) {
                if c.sel != vi {
                    c.sel = vi;
                    self.request_redraw();
                }
            }
            self.set_cursor_icon(CursorIcon::Default);
            return;
        }
        if self.draw_motion(px, py) {
            return;
        }
        if self.img_drag.is_some() {
            self.ui.hover = (px, py);
            self.image_drag_motion(px, py);
            return;
        }
        if self.img_move.is_some() {
            self.ui.hover = (px, py);
            self.image_move_motion(px, py);
            return;
        }
        if self.ui.col_drag.is_some() {
            self.ui.hover = (px, py);
            self.col_drag_motion(px);
            return;
        }
        if let Some((x0, w0, pi)) = self.ui.page_drag {
            self.ui.hover = (px, py);
            let fp = self.ui.font_px();
            let em = ((w0 + (px - x0) as f32) / fp).clamp(PAGE_MIN_EM, PAGE_MAX_EM);
            if let Some(pg) = self.ui.tab_mut().pages.get_mut(pi) {
                if pg.em.is_none_or(|e| (e - em).abs() > 0.01) {
                    pg.em = Some(em);
                    self.request_redraw();
                }
            }
            return;
        }
        if self.ui.line_drag.is_some() {
            self.ui.hover = (px, py);
            self.line_drag_motion(px, py);
            return;
        }
        if let Some(d) = self.ui.bar_drag {
            self.ui.hover = (px, py);
            self.bar_drag_to(d, px, py);
            return;
        }
        // Realce das barras de rolagem e das lixeiras de página ao passar o mouse.
        {
            let h = &self.ui.hits;
            let near = |b: &Option<ScrollBar>, p: (i32, i32)| b.is_some_and(|b| Rect::new(b.track.x - 4, b.track.y - 4, b.track.w + 8, b.track.h + 8).contains(p.0, p.1));
            let was = self.ui.hover;
            let changed = near(&h.hbar, was) != near(&h.hbar, (px, py))
                || near(&h.vbar, was) != near(&h.vbar, (px, py))
                || h.page_trash.iter().any(|(r, _)| r.contains(was.0, was.1) != r.contains(px, py))
                || (h.pages.len() > 1 && h.pages.iter().any(|(r, _)| r.contains(was.0, was.1) != r.contains(px, py)));
            let on_ui = near(&h.hbar, (px, py)) || near(&h.vbar, (px, py)) || h.page_trash.iter().any(|(r, _)| r.contains(px, py));
            if changed {
                self.request_redraw();
            }
            if on_ui {
                self.ui.hover = (px, py);
                self.set_cursor_icon(CursorIcon::Default);
                return;
            }
        }
        // Linha sob o mouse: mostra a alça ⠿ (de uma margem à outra da página).
        let line_hover = if self.ui.list_open || self.pointer_down || self.ui.draw_ed.is_some() {
            None
        } else {
            let (ox, _) = self.ui.hits.text_origin;
            let tw = self.ui.tab().editor_size.0 as i32;
            let gx = self.ui.hits.line_grip.map_or(ox, |(r, _)| r.x);
            (px >= gx.min(ox - self.ui.px(SP8)) && px < ox + tw).then(|| self.ui.hits.line_rows.iter().find(|r| py >= r.1 && py < r.2).map(|r| r.0)).flatten()
        };
        if line_hover != self.ui.line_hover {
            self.ui.line_hover = line_hover;
            self.request_redraw();
        }
        if self.ui.hits.line_grip.is_some_and(|(r, l)| Some(l) == line_hover && r.contains(px, py)) {
            self.ui.hover = (px, py);
            self.set_cursor_icon(CursorIcon::Grab);
            return;
        }
        let grip = if self.ui.list_open || self.pointer_down { None } else { self.ui.hits.page_grips.iter().find(|(r, _)| r.contains(px, py)).map(|&(_, i)| i) };
        if grip != self.ui.page_hover {
            self.ui.page_hover = grip;
            self.request_redraw();
        }
        if grip.is_some() {
            self.ui.hover = (px, py);
            self.set_cursor_icon(CursorIcon::EwResize);
            return;
        }
        let div = if self.ui.list_open || self.pointer_down {
            None
        } else {
            self.ui.hits.col_divs.iter().find(|(r, _, _)| r.contains(px, py)).map(|&(_, bi, ci)| (bi, ci))
        };
        if div != self.ui.col_hover {
            self.ui.col_hover = div;
            self.request_redraw();
        }
        if div.is_some() {
            self.ui.hover = (px, py);
            self.set_cursor_icon(CursorIcon::EwResize);
            return;
        }
        let free = !self.ui.list_open && !self.pointer_down;
        let edge = if free { self.image_edge_at(px, py) } else { None };
        let body = if free && edge.is_none() { self.image_body_at(px, py) } else { None };
        let hover = edge.map(|(i, _)| i).or(body).and_then(|i| self.ui.hits.images.get(i)).map(|h| (h.line, h.start));
        if hover != self.ui.img_hover {
            self.ui.img_hover = hover;
            self.request_redraw();
        }
        let rects = self.clickable_rects();
        let over_button = rects.iter().any(|r| r.contains(px, py));
        let h = &self.ui.hits;
        let over_editor = h.editor.contains(px, py) && !(self.ui.list_open && h.panel.contains(px, py));
        let icon = if let Some((_, e)) = edge {
            Self::edge_icon(e)
        } else if body.is_some() {
            CursorIcon::Grab
        } else if over_button {
            CursorIcon::Pointer
        } else if over_editor {
            CursorIcon::Text
        } else {
            CursorIcon::Default
        };
        self.set_cursor_icon(icon);

        let was = self.ui.hover;
        self.ui.hover = (px, py);
        if self.pointer_down && !self.ui.list_open {
            if let Some(c) = self.cell_hit(px, py).or_else(|| self.seg_hit(px, py)).or_else(|| self.column_hit(px, py)) {
                let (_, tab) = self.ui.ed();
                if tab.editor.selection() == Selection::None {
                    tab.editor.set_selection(Selection::Normal(tab.editor.cursor()));
                }
                tab.editor.set_cursor(c);
            } else {
                let (x, y) = self.editor_coords(px, py);
                let (fs, tab) = self.ui.ed();
                let before = tab.editor.cursor();
                tab.editor.action(fs, Action::Drag { x, y });
                let forward = self.ui.tab().editor.cursor() > before;
                self.snap_out_of_image(forward);
            }
            self.request_redraw();
        } else if rects.iter().any(|r| r.contains(was.0, was.1) != r.contains(px, py)) {
            self.request_redraw();
        }
    }

    /// Clique/arraste dentro de uma coluna → cursor no texto real.
    fn column_hit(&mut self, px: i32, py: i32) -> Option<Cursor> {
        let &(rect, bi, ci) = self.ui.hits.cols.iter().find(|(r, _, _)| r.contains(px, py))?;
        let col = self.ui.tabs[self.ui.active].columns.get(bi)?.cols.get(ci)?;
        let sub = col.buffer.hit((px - rect.x) as f32, (py - rect.y) as f32)?;
        let main = *col.map.get(sub.line).or(col.map.last())?;
        Some(Cursor::new(main, sub.index))
    }

    /// Clique/arraste num trecho de texto de uma faixa de imagem → cursor na linha crua.
    fn seg_hit(&self, px: i32, py: i32) -> Option<Cursor> {
        let h = self.ui.hits.segs.iter().find(|s| s.rect.contains(px, py))?;
        let seg = self.ui.tab().img_rows.get(h.ri)?.segs.get(h.si).filter(|s| s.start == h.start)?;
        let len = seg.end - seg.start;
        let bh = seg.buffer.layout_runs().last().map(|r| r.line_top + r.line_height).unwrap_or(1.0);
        let (x, y) = ((px - h.tx) as f32, ((py - h.ty) as f32).clamp(0.0, (bh - 1.0).max(0.0)));
        let idx = if x < 0.0 { 0 } else { seg.buffer.hit(x, y).map(|c| c.index).unwrap_or(len) };
        Some(Cursor::new(h.line, seg.start + idx.min(len)))
    }

    /// Clique numa célula de tabela → cursor na posição correspondente da linha crua.
    fn cell_hit(&self, px: i32, py: i32) -> Option<Cursor> {
        let h = self.ui.hits.cells.iter().find(|c| c.rect.contains(px, py))?;
        let tab = &self.ui.tabs[self.ui.active];
        let cell = tab.tables.get(h.bi)?.rows.get(h.ri)?.cells.get(h.ci)?;
        let len = cell.end - cell.start;
        let idx = if px < h.tx {
            0
        } else {
            cell.buffer.hit((px - h.tx) as f32, 1.0).map(|c| c.index).unwrap_or(len)
        };
        Some(Cursor::new(h.line, cell.start + idx.min(len)))
    }

    fn editor_coords(&self, px: i32, py: i32) -> (i32, i32) {
        let (ox, oy) = self.ui.hits.text_origin;
        (px - ox, py - oy)
    }

    fn on_pointer_press(&mut self, button: u32, serial: u32) {
        self.last_serial = serial;
        let (px, py) = self.phys();
        if let Some(g) = &self.ui.glyphs {
            if g.panel.contains(px, py) {
                if button == BTN_LEFT {
                    if let Some(&(_, fi)) = g.cells.iter().find(|(r, _)| r.contains(px, py)) {
                        self.glyph_insert(fi);
                    }
                }
            } else {
                self.close_glyphs();
            }
            return;
        }
        if let Some(c) = &self.ui.ctx {
            // Menu do botão direito aberto: clique numa ação a executa; fora, fecha.
            if c.panel.contains(px, py) {
                if let Some(&(_, vi)) = c.rows.iter().find(|(r, _)| r.contains(px, py)) {
                    if button == BTN_LEFT {
                        self.ctx_apply(vi);
                    }
                }
            } else {
                self.ui.ctx = None;
                self.request_redraw();
            }
            return;
        }
        if self.draw_press(px, py, button) {
            return;
        }
        if self.ui.picker.is_some() {
            if button == BTN_LEFT {
                self.picker_press(px, py);
            }
            return;
        }
        let h = &self.ui.hits;
        let (list_btn, new_btn, trash_btn, close_btn, header, editor, panel) =
            (h.list_btn, h.new_btn, h.trash_btn, h.close_btn, h.header, h.editor, h.panel);
        let tab_hit = h.tabs.iter().find(|(r, _)| r.contains(px, py)).map(|(_, i)| *i);
        let tab_close_hit = h.tab_closes.iter().find(|(r, _)| r.contains(px, py)).map(|(_, i)| *i);
        let checkbox_hit = h.checkboxes.iter().find(|(r, _, _)| r.contains(px, py)).map(|(_, l, i)| (*l, *i));
        let timer_hit = h.timers.iter().find(|(r, _)| r.contains(px, py)).map(|(_, l)| *l);
        let toggle_hit = h.toggles.iter().find(|(r, _, _)| r.contains(px, py)).map(|(_, l, i)| (*l, *i));
        if self.ui.slash.is_some() {
            self.ui.slash = None;
        }

        if self.ui.list_open {
            if panel.contains(px, py) {
                if button == BTN_LEFT {
                    if let Some(&(_, fi)) = self.ui.hits.rows.iter().find(|(r, _)| r.contains(px, py)) {
                        self.ui.list_sel = fi;
                        if let Some(p) = self.ui.selected_note_path() {
                            self.ui.list_open = false;
                            self.open_note(p);
                        }
                    }
                }
            } else if !list_btn.contains(px, py) || button != BTN_LEFT {
                self.ui.list_open = false;
                self.wake_cursor();
                self.request_redraw();
            } else {
                self.toggle_list();
            }
            return;
        }

        if let Some(i) = tab_close_hit {
            if button == BTN_LEFT {
                self.close_tab(i);
                return;
            }
        }
        if let Some(i) = tab_hit {
            match button {
                BTN_LEFT => self.switch_tab(i),
                BTN_MIDDLE => self.close_tab(i),
                _ => {}
            }
            return;
        }
        if button == BTN_LEFT {
            if list_btn.contains(px, py) {
                self.toggle_list();
                return;
            }
            if new_btn.contains(px, py) {
                self.new_note();
                return;
            }
            if trash_btn.contains(px, py) {
                self.trash_current();
                return;
            }
            if self.ui.csd && close_btn.contains(px, py) {
                self.exit = true;
                return;
            }
            if header.contains(px, py) {
                if let Some(seat) = &self.seat {
                    self.window.move_(seat, serial);
                }
                return;
            }
            if let Some(line) = timer_hit.filter(|_| button == BTN_LEFT) {
                let (ti, pi) = (self.ui.active, self.ui.tab().cur);
                self.timer_click(ti, pi, line);
                return;
            }
            if let Some((line, idx)) = checkbox_hit {
                self.toggle_checkbox(line, idx);
                return;
            }
            if let Some((line, idx)) = toggle_hit {
                self.toggle_fold(line, idx);
                return;
            }
        }
        if button == BTN_LEFT && !self.ui.list_open {
            if let Some(&(_, bi, ci)) = self.ui.hits.col_divs.iter().find(|(r, _, _)| r.contains(px, py)) {
                let now = Instant::now();
                let (t, pos, _) = self.last_click;
                let double = now - t < Duration::from_millis(400) && (pos.0 - self.pointer_pos.0).abs() < 5.0;
                self.last_click = (now, self.pointer_pos, 1);
                let Some(b) = self.ui.tab().columns.get(bi) else { return };
                let (line, base, max, w0) = (b.start, b.base, b.max, b.cols.iter().map(|c| c.w).collect::<Vec<_>>());
                if double {
                    // Duplo clique num divisor: colunas iguais na largura de leitura.
                    let n = w0.len();
                    self.set_col_widths(line, &vec![base / n as f32; n], base);
                    self.last_click = (now - Duration::from_secs(10), self.pointer_pos, 0);
                } else {
                    self.ui.tab_mut().undo.hold();
                    self.ui.col_drag = Some(ColDrag { bi, ci, line, x0: px, w0, base, max });
                }
                self.set_cursor_icon(CursorIcon::EwResize);
                self.request_redraw();
                return;
            }
            if let Some((i, edge)) = self.image_edge_at(px, py) {
                let h = &self.ui.hits.images[i];
                let (line, start, end) = (h.line, h.start, h.end);
                self.img_drag = Some(ImgDrag { line, start, end, w0: h.rect.w, h0: h.rect.h, x0: px, y0: py, edge });
                self.ui.images.set_resizing(true);
                self.select_image(line, start, end);
                self.ui.tab_mut().undo.hold();
                self.set_cursor_icon(Self::edge_icon(edge));
                return;
            }
            if let Some(i) = self.image_body_at(px, py) {
                let h = &self.ui.hits.images[i];
                let (line, start, end) = (h.line, h.start, h.end);
                self.select_image(line, start, end);
                self.img_move = Some(ImgMove { line, start, end, x0: px, y0: py, active: false });
                self.set_cursor_icon(CursorIcon::Grab);
                return;
            }
            if self.bar_press(px, py) {
                return;
            }
            if let Some(&(_, pi)) = self.ui.hits.page_trash.iter().find(|(r, _)| r.contains(px, py)) {
                let armed = self.ui.page_trash_armed.is_some_and(|(p, t)| p == pi && t.elapsed() < PAGE_TRASH_CONFIRM);
                if armed {
                    self.ui.page_trash_armed = None;
                    self.delete_page_at(pi);
                } else {
                    self.ui.page_trash_armed = Some((pi, Instant::now()));
                    self.request_redraw();
                }
                return;
            }
            if self.ui.page_trash_armed.take().is_some() {
                self.request_redraw();
            }
            if let Some((_, l)) = self.ui.hits.line_grip.filter(|(r, _)| r.contains(px, py)) {
                self.line_drag_start(l);
                return;
            }
            if self.ui.hits.page_add.contains(px, py) {
                self.new_page(true);
                return;
            }
            if let Some(&(_, pi)) = self.ui.hits.page_grips.iter().find(|(r, _)| r.contains(px, py)) {
                let now = Instant::now();
                let (t, pos, _) = self.last_click;
                let double = now - t < Duration::from_millis(400) && (pos.0 - self.pointer_pos.0).abs() < 5.0;
                self.last_click = (now, self.pointer_pos, 1);
                if double {
                    // Duplo clique na borda: esta página volta à largura padrão.
                    if let Some(pg) = self.ui.tab_mut().pages.get_mut(pi) {
                        pg.em = None;
                    }
                    self.save_page_widths();
                    self.last_click = (now - Duration::from_secs(10), self.pointer_pos, 0);
                } else {
                    let em = self.ui.tab().pages.get(pi).and_then(|p| p.em).unwrap_or(self.ui.page_em);
                    let w0 = em * self.ui.font_px();
                    self.ui.page_drag = Some((px, w0, pi));
                }
                self.set_cursor_icon(CursorIcon::EwResize);
                self.request_redraw();
                return;
            }
            // Clique em outra página: ela passa a ser a atual, com o cursor ali.
            let other = self.ui.hits.pages.iter().find(|(r, _)| r.contains(px, py)).copied();
            if let Some((r, pi)) = other.filter(|&(_, pi)| pi != self.ui.tab().cur) {
                self.ui.tab_mut().cur = pi;
                self.ui.img_sel = None;
                let (x, y) = (px - r.x, py - self.ui.hits.text_origin.1);
                let (fs, tab) = self.ui.ed();
                tab.editor.set_selection(Selection::None);
                tab.editor.action(fs, Action::Click { x, y });
                self.settle_cursor(Cursor::new(0, 0), true, false);
                self.snap_out_of_image(true);
                self.ui.hits.text_origin.0 = r.x;
                self.pointer_down = true;
                self.wake_cursor();
                self.after_input();
                self.request_redraw();
                return;
            }
        }
        if button == BTN_LEFT {
            self.ui.img_sel = None;
        }
        if button == BTN_LEFT {
            if let Some(c) = self.cell_hit(px, py).or_else(|| self.seg_hit(px, py)).or_else(|| self.column_hit(px, py)) {
                let (_, tab) = self.ui.ed();
                if self.modifiers.shift {
                    if tab.editor.selection() == Selection::None {
                        tab.editor.set_selection(Selection::Normal(tab.editor.cursor()));
                    }
                } else {
                    tab.editor.set_selection(Selection::None);
                }
                tab.editor.set_cursor(c);
                self.pointer_down = true;
                self.wake_cursor();
                self.request_redraw();
                self.after_input();
                return;
            }
        }
        if editor.contains(px, py) {
            let (x, y) = self.editor_coords(px, py);
            match button {
                BTN_LEFT => {
                    let now = Instant::now();
                    let (t, pos, count) = self.last_click;
                    let near = (pos.0 - self.pointer_pos.0).abs() < 5.0 && (pos.1 - self.pointer_pos.1).abs() < 5.0;
                    let count = if now - t < Duration::from_millis(400) && near { count + 1 } else { 1 };
                    self.last_click = (now, self.pointer_pos, count);
                    let action = if self.modifiers.shift {
                        Action::Drag { x, y }
                    } else {
                        match count {
                            1 => Action::Click { x, y },
                            2 => Action::DoubleClick { x, y },
                            _ => Action::TripleClick { x, y },
                        }
                    };
                    let (fs, tab) = self.ui.ed();
                    let before = tab.editor.cursor();
                    tab.editor.action(fs, action);
                    self.settle_cursor(before, true, false);
                    self.snap_out_of_image(true);
                    self.pointer_down = true;
                    self.wake_cursor();
                    self.request_redraw();
                    self.after_input();
                }
                BTN_MIDDLE => {
                    let (fs, tab) = self.ui.ed();
                    tab.editor.set_selection(Selection::None);
                    tab.editor.action(fs, Action::Click { x, y });
                    self.paste(true);
                }
                BTN_RIGHT => {
                    // Dentro da seleção, o menu age nela; fora, o cursor vai ao clique.
                    let hit = self.cell_hit(px, py).or_else(|| self.seg_hit(px, py)).or_else(|| self.column_hit(px, py));
                    let at = hit.or_else(|| self.ui.tab().editor.with_buffer(|b| b.hit(x as f32, y as f32)));
                    let inside = match (self.ui.tab().editor.selection_bounds(), at) {
                        (Some((a, b)), Some(c)) => a != b && c >= a && c <= b,
                        _ => false,
                    };
                    if !inside {
                        let (fs, tab) = self.ui.ed();
                        tab.editor.set_selection(Selection::None);
                        match hit {
                            Some(c) => tab.editor.set_cursor(c),
                            None => tab.editor.action(fs, Action::Click { x, y }),
                        }
                        self.settle_cursor(Cursor::new(0, 0), true, false);
                        self.snap_out_of_image(true);
                        self.after_input();
                    }
                    self.open_ctx(px, py);
                }
                _ => {}
            }
        }
    }

    fn on_pointer_release(&mut self, button: u32) {
        if button == BTN_LEFT {
            if let Some(pk) = self.ui.picker.as_mut() {
                pk.drag = None;
                return;
            }
        }
        if button == BTN_LEFT && self.ui.draw_ed.as_ref().is_some_and(|d| d.ed.dragging()) {
            let (px, py) = self.phys();
            let p = self.draw_units(px, py).unwrap_or_default();
            let out = self.ui.draw_ed.as_mut().map(|d| d.ed.release(p)).unwrap_or_default();
            self.draw_out(out);
            return;
        }
        if button == BTN_LEFT && self.ui.bar_drag.take().is_some() {
            self.request_redraw();
            self.on_pointer_motion();
            return;
        }
        if button == BTN_LEFT && self.ui.line_drag.is_some() {
            self.line_drag_drop();
            self.on_pointer_motion();
            return;
        }
        if button == BTN_LEFT && self.ui.page_drag.take().is_some() {
            self.save_page_widths();
            self.request_redraw();
            self.on_pointer_motion();
            return;
        }
        if button == BTN_LEFT && self.ui.col_drag.take().is_some() {
            // Fecha o grupo de desfazer: o arraste inteiro vira um só passo.
            self.ui.tab_mut().undo.release();
            self.request_redraw();
            self.on_pointer_motion();
            return;
        }
        if button == BTN_LEFT && self.img_drag.take().is_some() {
            self.ui.images.set_resizing(false);
            self.ui.tab_mut().undo.release();
            self.on_pointer_motion();
            return;
        }
        if button == BTN_LEFT && self.img_move.is_some() {
            self.image_move_drop();
            self.on_pointer_motion();
            return;
        }
        if button == BTN_LEFT && self.pointer_down {
            self.pointer_down = false;
            self.update_primary();
        }
    }

    /// Rolagem horizontal (touchpad ou Shift+roda): anda entre as páginas.
    fn on_hscroll(&mut self, dx: f64) {
        let step = (dx * 3.0 * self.ui.scale as f64) as f32;
        let tab = self.ui.tab_mut();
        if tab.pages.len() < 2 {
            return;
        }
        tab.hscroll += step;
        self.request_redraw();
    }

    fn on_scroll(&mut self, vertical: f64) {
        if vertical == 0.0 {
            return;
        }
        let (px, py) = self.phys();
        let n_ctx = self.ui.ctx_matches().len();
        if let Some(c) = self.ui.ctx.as_mut() {
            c.sel = if vertical > 0.0 { (c.sel + 1).min(n_ctx.saturating_sub(1)) } else { c.sel.saturating_sub(1) };
        } else if let Some(g) = self.ui.glyphs.as_mut() {
            g.scroll(if vertical > 0.0 { 1 } else { -1 });
        } else if self.ui.list_open && self.ui.hits.panel.contains(px, py) {
            self.ui.list_move(if vertical > 0.0 { 1 } else { -1 });
        } else if self.modifiers.ctrl {
            // Ctrl+roda: zoom (Ctrl+- agora é a régua de tela inteira).
            self.zoom_by(if vertical > 0.0 { -1 } else { 1 });
        } else {
            // Cada página rola sozinha: a que está sob o mouse.
            let pixels = (vertical * 3.0 * self.ui.scale as f64) as f32;
            let pi = self.ui.hits.pages.iter().find(|(r, _)| r.contains(px, py)).map(|&(_, i)| i);
            let Ui { font_system, tabs, active, .. } = &mut self.ui;
            let tab = &mut tabs[*active];
            let pi = pi.filter(|&i| i < tab.pages.len()).unwrap_or(tab.cur);
            tab.pages[pi].editor.action(font_system, Action::Scroll { pixels });
        }
        self.request_redraw();
    }
}

// =====================================================================
// Handlers do smithay-client-toolkit.
// =====================================================================

impl CompositorHandler for App {
    fn scale_factor_changed(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_surface::WlSurface, new_factor: i32) {
        if new_factor != self.ui.scale && new_factor >= 1 {
            self.ui.scale = new_factor;
            let _ = self.window.set_buffer_scale(new_factor as u32);
            self.request_redraw();
        }
    }

    fn transform_changed(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_surface::WlSurface, _: wl_output::Transform) {}

    fn frame(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_surface::WlSurface, _: u32) {
        self.frame_pending = false;
        if self.needs_redraw {
            self.draw();
        }
    }

    fn surface_enter(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_surface::WlSurface, _: &wl_output::WlOutput) {}
    fn surface_leave(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_surface::WlSurface, _: &wl_output::WlOutput) {}
}

impl OutputHandler for App {
    fn output_state(&mut self) -> &mut OutputState {
        &mut self.output_state
    }
    fn new_output(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_output::WlOutput) {}
    fn update_output(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_output::WlOutput) {}
    fn output_destroyed(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_output::WlOutput) {}
}

impl WindowHandler for App {
    fn request_close(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &Window) {
        self.exit = true;
    }

    fn configure(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &Window, configure: WindowConfigure, _: u32) {
        self.ui.csd = configure.decoration_mode == DecorationMode::Client;
        let (w, h) = match configure.new_size {
            (Some(w), Some(h)) => (w.get(), h.get()),
            _ => (self.ui.width, self.ui.height),
        };
        if (w, h) != (self.ui.width, self.ui.height) {
            self.ui.width = w;
            self.ui.height = h;
        }
        if !self.configured {
            self.configured = true;
            trace("primeiro configure");
            if let Some(tok) = self.pending_token.take() {
                self.activate(&tok);
            }
        }
        self.draw();
    }
}

impl ActivationHandler for App {
    type RequestUdata = ();
    fn new_token(&mut self, token: String, _: &RequestData<()>) {
        self.activate(&token);
    }
}

impl SeatHandler for App {
    fn seat_state(&mut self) -> &mut SeatState {
        &mut self.seat_state
    }

    fn new_seat(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_seat::WlSeat) {}

    fn new_capability(&mut self, _: &Connection, qh: &QueueHandle<Self>, seat: wl_seat::WlSeat, capability: Capability) {
        if self.seat.is_none() {
            self.seat = Some(seat.clone());
            if let Some(ddm) = &self.ddm {
                self.data_device = Some(ddm.get_data_device(qh, &seat));
            }
            if let Some(psm) = &self.psm {
                self.primary_device = Some(psm.get_selection_device(qh, &seat));
            }
        }
        if capability == Capability::Keyboard && self.keyboard.is_none() {
            let kbd = self
                .seat_state
                .get_keyboard_with_repeat(
                    qh,
                    &seat,
                    None,
                    self.loop_handle.clone(),
                    Box::new(|app: &mut App, _, event| app.on_key(&event)),
                )
                .ok();
            self.keyboard = kbd;
        }
        if capability == Capability::Pointer && self.pointer.is_none() {
            let cursor_surface = self.compositor.create_surface(qh);
            self.pointer = self
                .seat_state
                .get_pointer_with_theme::<App, ()>(qh, &seat, self.shm.wl_shm(), cursor_surface, ThemeSpec::default())
                .ok();
        }
    }

    fn remove_capability(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_seat::WlSeat, capability: Capability) {
        if capability == Capability::Keyboard {
            if let Some(k) = self.keyboard.take() {
                k.release();
            }
        }
        if capability == Capability::Pointer {
            self.pointer = None;
        }
    }

    fn remove_seat(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_seat::WlSeat) {}
}

impl KeyboardHandler for App {
    fn enter(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_keyboard::WlKeyboard, surface: &WlSurface, serial: u32, _: &[u32], _: &[Keysym]) {
        if self.window.wl_surface() == surface {
            self.last_serial = serial;
            self.ui.focused = true;
            self.wake_cursor();
            self.request_redraw();
        }
    }

    fn leave(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_keyboard::WlKeyboard, surface: &WlSurface, _: u32) {
        if self.window.wl_surface() == surface {
            self.ui.focused = false;
            self.pointer_down = false;
            self.flush();
            self.request_redraw();
        }
    }

    fn press_key(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_keyboard::WlKeyboard, serial: u32, event: KeyEvent) {
        self.last_serial = serial;
        self.on_key(&event);
    }

    fn repeat_key(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_keyboard::WlKeyboard, _: u32, event: KeyEvent) {
        self.on_key(&event);
    }

    fn release_key(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_keyboard::WlKeyboard, _: u32, _: KeyEvent) {}

    fn update_modifiers(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_keyboard::WlKeyboard, serial: u32, modifiers: Modifiers, _: RawModifiers, _: u32) {
        self.last_serial = serial;
        self.modifiers = modifiers;
    }
}

impl PointerHandler for App {
    fn pointer_frame(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_pointer::WlPointer, events: &[PointerEvent]) {
        for ev in events {
            if &ev.surface != self.window.wl_surface() {
                continue;
            }
            self.pointer_pos = ev.position;
            match ev.kind {
                PointerEventKind::Enter { serial } => {
                    self.last_serial = serial;
                    self.cursor_icon = CursorIcon::Default;
                    if let Some(p) = &self.pointer {
                        let _ = p.set_cursor(&self.conn, CursorIcon::Default);
                    }
                    self.on_pointer_motion();
                }
                PointerEventKind::Leave { .. } => {
                    self.ui.hover = (-1, -1);
                    self.request_redraw();
                }
                PointerEventKind::Motion { .. } => self.on_pointer_motion(),
                PointerEventKind::Press { button, serial, .. } => self.on_pointer_press(button, serial),
                PointerEventKind::Release { button, serial, .. } => {
                    self.last_serial = serial;
                    self.on_pointer_release(button);
                }
                PointerEventKind::Axis { vertical, horizontal, .. } => {
                    if horizontal.absolute != 0.0 {
                        self.on_hscroll(horizontal.absolute);
                    }
                    if vertical.absolute != 0.0 {
                        if self.modifiers.shift {
                            self.on_hscroll(vertical.absolute);
                        } else {
                            self.on_scroll(vertical.absolute);
                        }
                    }
                }
            }
        }
    }
}

impl ShmHandler for App {
    fn shm_state(&mut self) -> &mut Shm {
        &mut self.shm
    }
}

impl DataDeviceHandler for App {
    fn enter(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &WlDataDevice, _: f64, _: f64, _: &WlSurface) {
        let Some(offer) = self.data_device.as_ref().and_then(|d| d.data().drag_offer()) else { return };
        let mime = offer.with_mime_types(|m| {
            ["text/uri-list", "text/plain;charset=utf-8", "text/plain"].iter().find(|x| m.iter().any(|y| y == *x)).map(|x| x.to_string())
        });
        offer.accept_mime_type(self.last_serial, mime);
        offer.set_actions(DndAction::Copy, DndAction::Copy);
    }
    fn leave(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &WlDataDevice) {}
    fn motion(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &WlDataDevice, _: f64, _: f64) {}
    fn selection(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &WlDataDevice) {}
    fn drop_performed(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &WlDataDevice) {
        let Some(offer) = self.data_device.as_ref().and_then(|d| d.data().drag_offer()) else { return };
        let pick = offer.with_mime_types(|m| {
            if m.iter().any(|x| x == "text/uri-list") {
                Some(("text/uri-list".to_string(), PasteKind::Uris))
            } else {
                ["text/plain;charset=utf-8", "text/plain"].iter().find(|x| m.iter().any(|y| y == *x)).map(|x| (x.to_string(), PasteKind::Text))
            }
        });
        let Some((mime, kind)) = pick else { return };
        if let Ok(pipe) = offer.receive(mime) {
            self.read_pipe(pipe, kind, Some(offer));
        }
    }
}

impl DataOfferHandler for App {
    fn source_actions(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &mut DragOffer, _: DndAction) {}
    fn selected_action(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &mut DragOffer, _: DndAction) {}
}

impl DataSourceHandler for App {
    fn accept_mime(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &WlDataSource, _: Option<String>) {}

    fn send_request(&mut self, _: &Connection, _: &QueueHandle<Self>, source: &WlDataSource, _mime: String, fd: WritePipe) {
        if self.copy_source.as_ref().is_some_and(|s| s.inner() == source) {
            let text = self.clipboard_text.clone();
            std::thread::spawn(move || {
                let mut f = File::from(OwnedFd::from(fd));
                let _ = f.write_all(text.as_bytes());
            });
        }
    }

    fn cancelled(&mut self, _: &Connection, _: &QueueHandle<Self>, source: &WlDataSource) {
        if self.copy_source.as_ref().is_some_and(|s| s.inner() == source) {
            self.copy_source = None;
        }
    }

    fn dnd_dropped(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &WlDataSource) {}
    fn dnd_finished(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &WlDataSource) {}
    fn action(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &WlDataSource, _: DndAction) {}
}

impl PrimarySelectionDeviceHandler for App {
    fn selection(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &ZwpPrimarySelectionDeviceV1) {}
}

impl PrimarySelectionSourceHandler for App {
    fn send_request(&mut self, _: &Connection, _: &QueueHandle<Self>, source: &ZwpPrimarySelectionSourceV1, _mime: String, fd: WritePipe) {
        if self.primary_source.as_ref().is_some_and(|s| s.inner() == source) {
            let text = self.primary_text.clone();
            std::thread::spawn(move || {
                let mut f = File::from(OwnedFd::from(fd));
                let _ = f.write_all(text.as_bytes());
            });
        }
    }

    fn cancelled(&mut self, _: &Connection, _: &QueueHandle<Self>, source: &ZwpPrimarySelectionSourceV1) {
        if self.primary_source.as_ref().is_some_and(|s| s.inner() == source) {
            self.primary_source = None;
        }
    }
}

delegate_registry!(App);

impl ProvidesRegistryState for App {
    fn registry(&mut self) -> &mut RegistryState {
        &mut self.registry_state
    }
    registry_handlers![OutputState, SeatState];
}

smithay_client_toolkit::delegate_dispatch2!(App);
