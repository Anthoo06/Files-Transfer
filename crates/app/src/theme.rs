//! Thème visuel : fond noir, lueurs colorées douces, une seule couleur d'accent,
//! bordures fines et texte blanc / gris. Deux apparences : des halos (onze thèmes
//! prêts, ou les halos posés par l'utilisateur) ou une couleur pour toute l'application.
//!
//! egui ne sait pas flouter : les lueurs sont des maillages elliptiques dont la
//! transparence décroît en douceur du centre vers le bord.

use std::f32::consts::TAU;
use std::sync::Arc;

use eframe::egui::{
    self, pos2, vec2, Align2, Color32, CornerRadius, FontFamily, FontId, Mesh, Pos2, Rect, Response, Sense, Shadow, Shape, Stroke, StrokeKind, TextStyle, Ui,
    Vec2,
};
use tf_core::{Halo, Look, LookMode, Presence, Theme};

/// Police des titres et boutons (Segoe UI Semibold).
pub fn title_font(size: f32) -> FontId {
    FontId::new(size, FontFamily::Name("titre".into()))
}

/// Une lueur : position en fraction de la zone, taille en pixels (pour une hauteur de 620 px).
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Glow {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
    pub color: Color32,
}

fn g(x: f32, y: f32, w: f32, h: f32, (r, gr, b): (u8, u8, u8), a: f32) -> Glow {
    Glow { x, y, w, h, color: Color32::from_rgba_unmultiplied(r, gr, b, (a * 255.0) as u8) }
}

/// Ce qui est peint derrière l'interface : la couleur du fond et ses halos
/// (écran de connexion et écran principal).
#[derive(Clone, PartialEq, Debug)]
pub struct Scene {
    pub bg: Color32,
    pub login: Vec<Glow>,
    pub main: Vec<Glow>,
}

/// Palette et fond correspondant aux réglages d'apparence.
pub fn resolve(theme: Theme, look: &Look) -> (Palette, Scene) {
    match look.mode {
        LookMode::Couleur => {
            let c = c3(look.color);
            // Fond : la couleur très assombrie ; boutons : la couleur, éclaircie si trop sombre
            let bg = dark_enough(mix(Color32::BLACK, c, 0.13));
            (Palette::make(readable(c), bg), Scene { bg, login: vec![], main: vec![] })
        }
        LookMode::Clair => {
            let p = Palette::light(deep(c3(look.color)));
            (p, Scene { bg: p.bg, login: vec![], main: vec![] })
        }
        LookMode::Halos => match look.custom_theme() {
            Some(t) => custom_scene(&t.halos),
            None => preset(theme),
        },
    }
}

/// Palette et fond d'un thème de halos personnel.
pub fn custom_scene(halos: &[Halo]) -> (Palette, Scene) {
    let glows: Vec<Glow> = halos.iter().map(|h| halo_glow(h)).collect();
    // Accent : la couleur du plus grand halo
    let accent = halos.iter().max_by(|a, b| a.size.total_cmp(&b.size)).map_or(Color32::from_rgb(103, 232, 249), |h| readable(c3(h.color)));
    (Palette::make(accent, Color32::BLACK), Scene { bg: Color32::BLACK, login: glows.clone(), main: glows })
}

/// Lueur dessinée pour un halo posé par l'utilisateur.
pub fn halo_glow(h: &Halo) -> Glow {
    let [r, gr, b] = h.color;
    g(h.x, h.y, h.size, h.size, (r, gr, b), 0.42)
}

/// Palette et fond d'un thème prêt.
pub fn preset(theme: Theme) -> (Palette, Scene) {
    let p = Palette::of(theme);
    (p, Scene { bg: p.bg, login: preset_glows(theme, true), main: preset_glows(theme, false) })
}

/// Halos d'un thème prêt, convertis pour l'éditeur (point de départ d'un thème personnel).
pub fn preset_halos(theme: Theme) -> Vec<Halo> {
    preset_glows(theme, false)
        .iter()
        .map(|gl| {
            let [r, gr, b, _] = gl.color.to_srgba_unmultiplied();
            Halo { x: gl.x.clamp(0.0, 1.0), y: gl.y.clamp(0.0, 1.0), size: gl.w.max(gl.h).min(HALO_MAX), color: [r, gr, b] }
        })
        .collect()
}

/// Taille des halos (pixels pour 620 px de haut).
pub const HALO_MIN: f32 = 80.0;
pub const HALO_MAX: f32 = 1200.0;

fn c3([r, g, b]: [u8; 3]) -> Color32 {
    Color32::from_rgb(r, g, b)
}

/// Couleur assez claire pour un bouton sur fond sombre (éclaircie si besoin, teinte gardée).
pub fn readable(c: Color32) -> Color32 {
    let mut out = c;
    let mut t = 0.0;
    while luminance(out) < 0.42 && t < 1.0 {
        t += 0.05;
        out = mix(c, Color32::WHITE, t);
    }
    out
}

/// Couleur assez foncée pour un bouton ou un lien sur fond clair (assombrie si besoin, teinte gardée).
pub fn deep(c: Color32) -> Color32 {
    let mut out = c;
    let mut t = 0.0;
    while luminance(out) > 0.42 && t < 1.0 {
        t += 0.05;
        out = mix(c, Color32::BLACK, t);
    }
    out
}

#[derive(Clone, Copy, PartialEq)]
pub struct Palette {
    pub bg: Color32,
    pub surface: Color32,
    pub field: Color32,
    pub line: Color32,
    pub line_strong: Color32,
    pub text: Color32,
    pub muted: Color32,
    pub accent: Color32,
    /// Texte posé sur l'accent
    pub on_accent: Color32,
    pub danger: Color32,
    pub warn: Color32,
    /// Fond clair (texte foncé)
    pub light: bool,
}

impl Palette {
    /// Palette d'un thème prêt.
    pub fn of(theme: Theme) -> Palette {
        let rgb = |r, g, b| Color32::from_rgb(r, g, b);
        // Couleur d'accent et couleur du fond
        let (accent, bg) = match theme {
            Theme::Horizon => (rgb(103, 232, 249), Color32::BLACK),
            Theme::Aurore => (rgb(94, 234, 212), Color32::BLACK),
            Theme::Crepuscule => (rgb(253, 186, 116), Color32::BLACK),
            Theme::Abysse => (rgb(96, 165, 250), Color32::BLACK),
            Theme::Sable => (rgb(232, 194, 140), rgb(20, 15, 9)),
            Theme::Foret => (rgb(134, 239, 172), rgb(3, 11, 7)),
            Theme::Braise => (rgb(253, 164, 107), Color32::BLACK),
            Theme::Constellation => (rgb(196, 181, 253), rgb(3, 3, 9)),
            Theme::Neon => (rgb(232, 121, 249), Color32::BLACK),
            Theme::Lagon => (rgb(45, 212, 191), rgb(2, 12, 16)),
            Theme::Galaxie => (rgb(167, 139, 250), rgb(5, 3, 12)),
        };
        Palette::make(accent, bg)
    }

    /// Palette claire : fond blanc cassé, cartes blanches, texte presque noir.
    pub fn light(accent: Color32) -> Palette {
        let rgb = |r, g, b| Color32::from_rgb(r, g, b);
        Palette {
            bg: rgb(243, 244, 246),
            surface: Color32::WHITE,
            field: rgb(248, 248, 250),
            line: Color32::from_black_alpha(26),
            line_strong: Color32::from_black_alpha(48),
            text: rgb(24, 24, 27),
            muted: rgb(96, 96, 106),
            accent,
            on_accent: if luminance(accent) < 0.55 { Color32::WHITE } else { rgb(9, 9, 11) },
            danger: rgb(220, 38, 38),
            warn: rgb(180, 83, 9),
            light: true,
        }
    }

    /// Voile pour survols, cartes et pastilles : blanc sur fond sombre, noir sur fond clair.
    pub fn tint(&self, a: u8) -> Color32 {
        if self.light {
            Color32::from_black_alpha(a)
        } else {
            Color32::from_white_alpha(a)
        }
    }

    /// Palette à partir d'une couleur d'accent et d'une couleur de fond.
    pub fn make(accent: Color32, bg: Color32) -> Palette {
        let rgb = |r, g, b| Color32::from_rgb(r, g, b);
        // Fenêtres et champs : un peu plus clairs que le fond, de la même teinte
        let lift = |t: f32| if bg == Color32::BLACK { None } else { Some(mix(bg, Color32::WHITE, t)) };
        Palette {
            bg,
            surface: lift(0.045).unwrap_or(rgb(12, 12, 14)),
            field: lift(0.06).unwrap_or(rgb(14, 14, 17)),
            line: Color32::from_white_alpha(24),
            line_strong: Color32::from_white_alpha(42),
            text: Color32::from_rgb(244, 244, 245),
            muted: Color32::from_rgb(161, 161, 170),
            accent,
            // Accent choisi sombre : texte blanc sur les boutons, sinon illisible
            on_accent: if luminance(accent) < 0.35 { Color32::WHITE } else { Color32::from_rgb(9, 9, 11) },
            danger: Color32::from_rgb(248, 113, 113),
            warn: Color32::from_rgb(252, 211, 77),
            light: false,
        }
    }
}

/// Lueurs d'un thème prêt, sur l'écran de connexion (`login`) ou l'écran principal.
pub fn preset_glows(theme: Theme, login: bool) -> Vec<Glow> {
    {
        const CYAN: (u8, u8, u8) = (34, 211, 238);
        const TEAL: (u8, u8, u8) = (20, 184, 166);
        const BLUE: (u8, u8, u8) = (59, 130, 246);
        const ORANGE: (u8, u8, u8) = (249, 115, 22);
        const PURPLE: (u8, u8, u8) = (168, 85, 247);
        const DEEP: (u8, u8, u8) = (37, 99, 235);
        match (theme, login) {
            (Theme::Horizon, true) => vec![g(0.5, 1.0, 900.0, 240.0, CYAN, 0.55)],
            (Theme::Horizon, false) => vec![g(0.5, 1.0, 1300.0, 200.0, CYAN, 0.30)],
            (Theme::Aurore, true) => vec![g(0.18, 0.08, 420.0, 420.0, TEAL, 0.45), g(0.86, 0.22, 380.0, 380.0, BLUE, 0.40)],
            (Theme::Aurore, false) => vec![g(0.12, 0.0, 520.0, 400.0, TEAL, 0.24), g(0.92, 0.04, 480.0, 400.0, BLUE, 0.22)],
            (Theme::Crepuscule, true) => vec![g(0.0, 0.0, 480.0, 480.0, ORANGE, 0.42), g(1.0, 1.0, 480.0, 480.0, PURPLE, 0.45)],
            (Theme::Crepuscule, false) => vec![g(0.0, 0.0, 520.0, 460.0, ORANGE, 0.20), g(1.0, 1.0, 620.0, 500.0, PURPLE, 0.24)],
            (Theme::Abysse, true) => vec![g(0.5, -0.08, 900.0, 620.0, DEEP, 0.38)],
            (Theme::Abysse, false) => vec![g(0.5, -0.14, 1300.0, 620.0, DEEP, 0.22)],
            // Voile doré à peine visible, très large
            (Theme::Sable, _) => vec![g(0.5, -0.25, 1800.0, 560.0, (217, 119, 6), 0.13)],
            // Une grande lueur verte, une petite en face
            (Theme::Foret, _) => vec![g(-0.05, 1.05, 1000.0, 800.0, (34, 197, 94), 0.26), g(1.0, -0.02, 420.0, 320.0, (16, 185, 129), 0.13)],
            // Petite, très lumineuse : un cœur orange dans du rouge
            (Theme::Braise, _) => vec![g(0.5, 1.03, 420.0, 170.0, (239, 68, 68), 0.62), g(0.5, 1.03, 170.0, 70.0, (251, 146, 60), 0.75)],
            // Beaucoup de petites lueurs de couleurs différentes
            (Theme::Constellation, _) => vec![
                g(0.08, 0.14, 110.0, 110.0, (167, 139, 250), 0.45),
                g(0.27, 0.62, 70.0, 70.0, (34, 211, 238), 0.50),
                g(0.44, 0.08, 60.0, 60.0, (255, 255, 255), 0.30),
                g(0.62, 0.36, 130.0, 130.0, (236, 72, 153), 0.30),
                g(0.88, 0.12, 80.0, 80.0, (34, 211, 238), 0.45),
                g(0.93, 0.66, 150.0, 150.0, (167, 139, 250), 0.38),
                g(0.15, 0.90, 140.0, 140.0, (59, 130, 246), 0.35),
                g(0.55, 0.92, 90.0, 90.0, (255, 255, 255), 0.22),
                g(0.75, 0.84, 60.0, 60.0, (236, 72, 153), 0.45),
                g(0.36, 0.33, 50.0, 50.0, (255, 255, 255), 0.25),
            ],
            // Deux bandes fines et larges
            (Theme::Neon, _) => vec![g(0.5, 0.0, 1900.0, 95.0, (217, 70, 239), 0.50), g(0.5, 1.0, 1900.0, 95.0, (34, 211, 238), 0.50)],
            // Trois lueurs moyennes qui se chevauchent
            (Theme::Lagon, _) => vec![
                g(0.18, 0.92, 620.0, 480.0, (20, 184, 166), 0.24),
                g(0.78, 1.0, 720.0, 440.0, (6, 182, 212), 0.22),
                g(0.52, 0.62, 420.0, 300.0, (52, 211, 153), 0.10),
            ],
            // Très grand nuage central et deux plus petits
            (Theme::Galaxie, _) => vec![
                g(0.5, 0.45, 1150.0, 720.0, (124, 58, 237), 0.20),
                g(0.22, 0.28, 380.0, 300.0, (59, 130, 246), 0.20),
                g(0.80, 0.72, 400.0, 330.0, (236, 72, 153), 0.18),
            ],
        }
    }
}

/// Nom affiché d'un thème.
pub fn theme_name(t: Theme) -> &'static str {
    tf_core::i18n::tr(match t {
        Theme::Horizon => "Horizon",
        Theme::Aurore => "Aurore",
        Theme::Crepuscule => "Crépuscule",
        Theme::Abysse => "Abysse",
        Theme::Sable => "Sable",
        Theme::Foret => "Forêt",
        Theme::Braise => "Braise",
        Theme::Constellation => "Constellation",
        Theme::Neon => "Néon",
        Theme::Lagon => "Lagon",
        Theme::Galaxie => "Galaxie",
    })
}

pub const THEMES: [Theme; 11] = [
    Theme::Horizon,
    Theme::Aurore,
    Theme::Crepuscule,
    Theme::Abysse,
    Theme::Sable,
    Theme::Foret,
    Theme::Braise,
    Theme::Constellation,
    Theme::Neon,
    Theme::Lagon,
    Theme::Galaxie,
];

// ------------------------------------------------------------------ Polices et style

/// Charge les polices Windows (si présentes) : Segoe UI pour le texte, Segoe UI Semibold pour les titres.
pub fn install_fonts(ctx: &egui::Context) {
    let mut fonts = egui::FontDefinitions::default();
    let dir = std::env::var_os("WINDIR").map(|w| std::path::PathBuf::from(w).join("Fonts")).unwrap_or_default();
    let load = |f: &str| std::fs::read(dir.join(f)).ok();

    let mut title = vec![];
    if let Some(b) = load("seguisb.ttf") {
        fonts.font_data.insert("segoe-semibold".into(), Arc::new(egui::FontData::from_owned(b)));
        title.push("segoe-semibold".to_string());
    }
    // Symboles (✔ ⚠ ⬇ …) en une seule couleur, avant les émojis colorés d'egui
    if let Some(b) = load("seguisym.ttf") {
        fonts.font_data.insert("symboles".into(), Arc::new(egui::FontData::from_owned(b)));
        fonts.families.entry(FontFamily::Proportional).or_default().insert(0, "symboles".into());
        title.push("symboles".to_string());
    }
    if let Some(b) = load("segoeui.ttf") {
        fonts.font_data.insert("segoe".into(), Arc::new(egui::FontData::from_owned(b)));
        fonts.families.entry(FontFamily::Proportional).or_default().insert(0, "segoe".into());
    }
    // Chinois (et noms d'amis en écriture chinoise ou japonaise) : police de Windows, en dernier recours
    if let Some(b) = ["msyh.ttc", "msyh.ttf", "simsun.ttc", "msjh.ttc"].iter().find_map(|f| load(f)) {
        fonts.font_data.insert("cjk".into(), Arc::new(egui::FontData::from_owned(b)));
        fonts.families.entry(FontFamily::Proportional).or_default().push("cjk".into());
        fonts.families.entry(FontFamily::Monospace).or_default().push("cjk".into());
    }
    title.extend(fonts.families.get(&FontFamily::Proportional).cloned().unwrap_or_default());
    fonts.families.insert(FontFamily::Name("titre".into()), title);
    ctx.set_fonts(fonts);
}

pub fn apply_style(ctx: &egui::Context, p: &Palette) {
    let mode = if p.light { egui::Theme::Light } else { egui::Theme::Dark };
    ctx.set_theme(mode);
    let p = *p;
    ctx.style_mut_of(mode, move |s| {
        use TextStyle::*;
        s.text_styles = [
            (Heading, title_font(22.0)),
            (Body, FontId::proportional(14.5)),
            (Button, title_font(14.0)),
            (Small, FontId::proportional(12.5)),
            (Monospace, FontId::monospace(13.5)),
        ]
        .into();
        s.spacing.item_spacing = vec2(8.0, 8.0);
        s.spacing.button_padding = vec2(12.0, 6.0);
        s.spacing.interact_size.y = 30.0;
        s.spacing.window_margin = egui::Margin::same(20);

        let v = &mut s.visuals;
        *v = if p.light { egui::Visuals::light() } else { egui::Visuals::dark() };
        v.override_text_color = Some(p.text);
        v.weak_text_color = Some(p.muted);
        v.panel_fill = Color32::TRANSPARENT;
        v.window_fill = p.surface;
        v.window_stroke = Stroke::new(1.0, p.line_strong);
        v.window_corner_radius = CornerRadius::same(16);
        v.window_shadow = Shadow { offset: [0, 12], blur: 48, spread: 0, color: Color32::from_black_alpha(if p.light { 40 } else { 200 }) };
        v.popup_shadow = Shadow { offset: [0, 6], blur: 24, spread: 0, color: Color32::from_black_alpha(if p.light { 36 } else { 160 }) };
        v.menu_corner_radius = CornerRadius::same(10);
        v.extreme_bg_color = p.field;
        v.text_edit_bg_color = Some(p.field);
        v.faint_bg_color = p.surface;
        v.hyperlink_color = p.accent;
        v.warn_fg_color = p.warn;
        v.error_fg_color = p.danger;
        v.selection.bg_fill = with_alpha(p.accent, 70);
        v.selection.stroke = Stroke::new(1.0, with_alpha(p.accent, 200));
        v.text_cursor.stroke = Stroke::new(2.0, p.accent);

        let w = &mut v.widgets;
        let r = CornerRadius::same(10);
        w.noninteractive.bg_stroke = Stroke::new(1.0, p.line);
        w.noninteractive.fg_stroke = Stroke::new(1.0, p.text);
        w.noninteractive.corner_radius = r;
        for (st, fill, stroke) in [
            (&mut w.inactive, p.tint(8), p.line),
            (&mut w.hovered, p.tint(16), p.line_strong),
            (&mut w.active, p.tint(22), with_alpha(p.accent, 160)),
            (&mut w.open, p.tint(16), p.line_strong),
        ] {
            st.bg_fill = fill;
            st.weak_bg_fill = fill;
            st.bg_stroke = Stroke::new(1.0, stroke);
            st.fg_stroke = Stroke::new(1.5, p.text);
            st.corner_radius = r;
            st.expansion = 0.0;
        }
    });
}

// ------------------------------------------------------------------ Couleurs

pub fn with_alpha(c: Color32, a: u8) -> Color32 {
    Color32::from_rgba_unmultiplied(c.r(), c.g(), c.b(), a)
}

/// Luminance perçue (0 noir, 1 blanc).
pub fn luminance(c: Color32) -> f32 {
    (0.2126 * c.r() as f32 + 0.7152 * c.g() as f32 + 0.0722 * c.b() as f32) / 255.0
}

/// Couleur de fond assez sombre pour du texte blanc (assombrie si besoin, teinte gardée).
pub fn dark_enough(c: Color32) -> Color32 {
    const MAX: f32 = 0.16;
    let l = luminance(c);
    if l <= MAX {
        c
    } else {
        mix(c, Color32::BLACK, 1.0 - MAX / l)
    }
}

/// Mélange de deux couleurs opaques (t = part de `b`).
pub fn mix(a: Color32, b: Color32, t: f32) -> Color32 {
    let l = |x: u8, y: u8| (x as f32 + (y as f32 - x as f32) * t).round() as u8;
    Color32::from_rgb(l(a.r(), b.r()), l(a.g(), b.g()), l(a.b(), b.b()))
}

// ------------------------------------------------------------------ Lueurs

/// Lueur elliptique : `color` au centre, transparente au bord, décroissance en cloche.
pub fn glow(center: Pos2, radius: Vec2, color: Color32) -> Shape {
    const RINGS: usize = 10;
    const SEG: u32 = 64;
    let k = |f: f32| {
        let e = (-3.0_f32).exp();
        (((-3.0 * f * f).exp()) - e) / (1.0 - e)
    };
    let scale = |c: Color32, t: f32| {
        let a = c.to_array();
        let m = |x: u8| (x as f32 * t).round() as u8;
        Color32::from_rgba_premultiplied(m(a[0]), m(a[1]), m(a[2]), m(a[3]))
    };
    let mut mesh = Mesh::default();
    mesh.colored_vertex(center, color);
    for ring in 1..=RINGS {
        let f = ring as f32 / RINGS as f32;
        let col = scale(color, k(f));
        for s in 0..SEG {
            let a = TAU * s as f32 / SEG as f32;
            mesh.colored_vertex(center + vec2(a.cos() * radius.x, a.sin() * radius.y) * f, col);
        }
    }
    for s in 0..SEG {
        mesh.add_triangle(0, 1 + s, 1 + (s + 1) % SEG);
    }
    for ring in 1..RINGS as u32 {
        let base = 1 + (ring - 1) * SEG;
        let next = base + SEG;
        for s in 0..SEG {
            let (a, b) = (base + s, base + (s + 1) % SEG);
            let (c, d) = (next + s, next + (s + 1) % SEG);
            mesh.add_triangle(a, b, c);
            mesh.add_triangle(b, d, c);
        }
    }
    Shape::mesh(mesh)
}

/// Fond de la fenêtre : couleur et lueurs de l'apparence choisie.
pub fn paint_background(ui: &Ui, scene: &Scene, login: bool) {
    paint_scene(ui.painter(), ui.max_rect(), scene, login);
}

/// Fond et lueurs dans `rect` (la fenêtre, ou un aperçu miniature).
pub fn paint_scene(painter: &egui::Painter, rect: Rect, scene: &Scene, login: bool) {
    painter.rect_filled(rect, 0.0, scene.bg);
    let scale = rect.height() / 620.0;
    // L'écran principal est couvert de cartes : ses lueurs sont un peu renforcées.
    let boost = if login { 1.0 } else { 1.4 };
    for gl in if login { &scene.login } else { &scene.main } {
        let c = pos2(rect.left() + rect.width() * gl.x, rect.top() + rect.height() * gl.y);
        let [r, gr, b, a] = gl.color.to_srgba_unmultiplied();
        let color = Color32::from_rgba_unmultiplied(r, gr, b, (a as f32 * boost).min(255.0) as u8);
        // Un peu plus large que la maquette : le flou CSS étalait la lumière.
        painter.add(glow(c, vec2(gl.w, gl.h) * 0.58 * scale, color));
    }
}

// ------------------------------------------------------------------ Composants

/// Carte : fond à peine éclairci, bordure fine (couleur d'accent si `highlight`).
pub fn card<R>(ui: &mut Ui, p: &Palette, highlight: bool, add: impl FnOnce(&mut Ui) -> R) -> egui::InnerResponse<R> {
    egui::Frame::new()
        .inner_margin(egui::Margin::symmetric(16, 14))
        .corner_radius(12)
        .fill(p.tint(6))
        .stroke(Stroke::new(1.0, if highlight { with_alpha(p.accent, 120) } else { p.line }))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            add(ui)
        })
}

/// Bouton principal : couleur d'accent pleine, texte sombre, légère lueur au survol.
pub fn primary_button(ui: &mut Ui, p: &Palette, text: &str, enabled: bool, width: Option<f32>) -> Response {
    // Couleur « à remplir » : la vraie couleur (active ou désactivée) est donnée au dessin
    let galley = ui.painter().layout_no_wrap(text.to_string(), title_font(14.5), Color32::PLACEHOLDER);
    let size = vec2(width.unwrap_or(galley.size().x + 32.0), 38.0);
    let (rect, resp) = ui.allocate_exact_size(size, if enabled { Sense::click() } else { Sense::hover() });
    if ui.is_rect_visible(rect) {
        let painter = ui.painter();
        let (fill, color) = if !enabled {
            (p.tint(18), p.muted)
        } else if resp.hovered() {
            painter.add(Shadow { offset: [0, 0], blur: 22, spread: 0, color: with_alpha(p.accent, 90) }.as_shape(rect, 10.0));
            (mix(p.accent, Color32::WHITE, 0.15), p.on_accent)
        } else {
            (p.accent, p.on_accent)
        };
        painter.rect_filled(rect, 10.0, fill);
        painter.galley(rect.center() - galley.size() / 2.0, galley, color);
    }
    if enabled {
        resp.on_hover_cursor(egui::CursorIcon::PointingHand)
    } else {
        resp
    }
}

/// Bouton d'action destructrice : rouge plein, texte blanc.
pub fn danger_button(ui: &mut Ui, p: &Palette, text: &str, width: Option<f32>) -> Response {
    let galley = ui.painter().layout_no_wrap(text.to_string(), title_font(14.5), Color32::WHITE);
    let size = vec2(width.unwrap_or(galley.size().x + 32.0), 38.0);
    let (rect, resp) = ui.allocate_exact_size(size, Sense::click());
    if ui.is_rect_visible(rect) {
        let painter = ui.painter();
        let fill = if resp.hovered() {
            painter.add(Shadow { offset: [0, 0], blur: 22, spread: 0, color: with_alpha(p.danger, 90) }.as_shape(rect, 10.0));
            mix(p.danger, Color32::WHITE, 0.12)
        } else {
            p.danger
        };
        painter.rect_filled(rect, 10.0, fill);
        painter.galley(rect.center() - galley.size() / 2.0, galley, Color32::WHITE);
    }
    resp.on_hover_cursor(egui::CursorIcon::PointingHand)
}

/// Bouton secondaire : transparent, bordure fine, texte de la couleur donnée.
pub fn ghost_button(ui: &mut Ui, p: &Palette, text: &str, color: Color32) -> Response {
    ghost_button_sized(ui, p, text, color, None)
}

/// Bouton secondaire de largeur imposée.
pub fn ghost_button_sized(ui: &mut Ui, p: &Palette, text: &str, color: Color32, width: Option<f32>) -> Response {
    let galley = ui.painter().layout_no_wrap(text.to_string(), title_font(13.5), color);
    let size = vec2(width.unwrap_or(galley.size().x + 26.0), 34.0);
    let (rect, resp) = ui.allocate_exact_size(size, Sense::click());
    if ui.is_rect_visible(rect) {
        let painter = ui.painter();
        let hovered = resp.hovered();
        if hovered {
            painter.rect_filled(rect, 9.0, p.tint(12));
        }
        painter.rect_stroke(rect, 9.0, Stroke::new(1.0, if hovered { with_alpha(p.text, 70) } else { p.line_strong }), StrokeKind::Inside);
        painter.galley(rect.center() - galley.size() / 2.0, galley, color);
    }
    resp.on_hover_cursor(egui::CursorIcon::PointingHand)
}

/// Petite étiquette avec un point coloré (non cliquable).
pub fn tag(ui: &mut Ui, p: &Palette, text: &str, dot: Color32) -> Response {
    let galley = ui.painter().layout_no_wrap(text.to_string(), FontId::proportional(12.5), p.muted);
    let (rect, resp) = ui.allocate_exact_size(galley.size() + vec2(30.0, 10.0), Sense::hover());
    let painter = ui.painter();
    painter.rect_stroke(rect, rect.height() / 2.0, Stroke::new(1.0, p.line), StrokeKind::Inside);
    let c = pos2(rect.left() + 12.0, rect.center().y);
    painter.circle_filled(c, 6.0, with_alpha(dot, 40));
    painter.circle_filled(c, 3.0, dot);
    painter.galley(pos2(rect.left() + 21.0, rect.center().y - galley.size().y / 2.0), galley, p.muted);
    resp
}

/// Titre de section en petites capitales grises espacées.
pub fn section(ui: &mut Ui, p: &Palette, text: &str) {
    ui.add_space(2.0);
    ui.label(egui::RichText::new(text.to_uppercase()).font(title_font(11.5)).color(p.muted).extra_letter_spacing(1.1));
}

/// Barre de progression fine, couleur d'accent, avec une lueur quand elle avance.
pub fn progress(ui: &mut Ui, p: &Palette, frac: f32, active: bool) {
    let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), 8.0), Sense::hover());
    let bar = Rect::from_center_size(rect.center(), vec2(rect.width(), 4.0));
    let painter = ui.painter();
    painter.rect_filled(bar, 2.0, p.tint(20));
    let frac = frac.clamp(0.0, 1.0);
    if frac > 0.0 {
        let fill = Rect::from_min_size(bar.min, vec2((bar.width() * frac).max(4.0), bar.height()));
        if active {
            painter.add(Shadow { offset: [0, 0], blur: 12, spread: 0, color: with_alpha(p.accent, 130) }.as_shape(fill, 2.0));
        }
        painter.rect_filled(fill, 2.0, p.accent);
    }
}

/// État montré par la pastille d'un avatar.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Dot {
    Offline,
    Online,
    Away,
    Busy,
}

impl Dot {
    /// Pastille d'un ami (ou de soi) : hors ligne et invisible se ressemblent.
    pub fn of(online: bool, presence: Presence) -> Dot {
        match presence {
            _ if !online => Dot::Offline,
            Presence::Online => Dot::Online,
            Presence::Away => Dot::Away,
            Presence::Busy => Dot::Busy,
            Presence::Invisible => Dot::Offline,
        }
    }
}

/// Couleur d'un statut (absent : ambre, ne pas déranger : rouge).
pub fn presence_color(p: &Palette, presence: Presence) -> Color32 {
    match presence {
        Presence::Online => p.accent,
        Presence::Away => Color32::from_rgb(250, 176, 5),
        Presence::Busy => Color32::from_rgb(240, 71, 71),
        Presence::Invisible => p.muted,
    }
}

/// Point d'état : accent lumineux en ligne, lune ambre absent, rond rouge barré
/// « ne pas déranger », cercle gris hors ligne (ou invisible).
pub fn status_dot(painter: &egui::Painter, p: &Palette, center: Pos2, dot: Dot) {
    match dot {
        Dot::Online => {
            painter.add(glow(center, vec2(9.0, 9.0), with_alpha(p.accent, 110)));
            painter.circle_filled(center, 4.0, p.accent);
        }
        Dot::Away => {
            let c = presence_color(p, Presence::Away);
            painter.circle_filled(center, 4.2, c);
            // Croissant : un disque couleur de fond mange le coin
            painter.circle_filled(center + vec2(-2.0, -2.0), 2.7, p.bg);
        }
        Dot::Busy => {
            let c = presence_color(p, Presence::Busy);
            painter.circle_filled(center, 4.2, c);
            painter.line_segment([center + vec2(-2.2, 0.0), center + vec2(2.2, 0.0)], Stroke::new(1.4, p.bg));
        }
        Dot::Offline => {
            painter.circle_stroke(center, 3.5, Stroke::new(1.0, p.muted));
        }
    }
}

/// Pastille ronde avec l'initiale.
pub fn avatar(ui: &mut Ui, p: &Palette, name: &str, size: f32, dot: Option<Dot>) -> Response {
    let (rect, resp) = ui.allocate_exact_size(vec2(size, size), Sense::hover());
    let painter = ui.painter();
    painter.circle_filled(rect.center(), size / 2.0, p.tint(10));
    painter.circle_stroke(rect.center(), size / 2.0 - 0.5, Stroke::new(1.0, p.line_strong));
    let initial = name.chars().next().map(|c| c.to_uppercase().to_string()).unwrap_or_default();
    painter.text(rect.center(), Align2::CENTER_CENTER, initial, title_font(size * 0.42), p.text);
    if let Some(d) = dot {
        let at = rect.right_bottom() - vec2(size * 0.12, size * 0.12);
        painter.circle_filled(at, 5.5, p.bg);
        status_dot(painter, p, at, d);
    }
    resp
}

/// Logo : carré arrondi à bordure fine, flèche couleur d'accent.
pub fn logo(ui: &mut Ui, p: &Palette, size: f32) {
    let (rect, _) = ui.allocate_exact_size(vec2(size, size), Sense::hover());
    let painter = ui.painter();
    painter.rect_filled(rect, size * 0.27, p.tint(8));
    painter.rect_stroke(rect, size * 0.27, Stroke::new(1.0, p.line_strong), StrokeKind::Inside);
    let s = Stroke::new((size * 0.045).max(1.6), p.accent);
    // Flèche → dessinée dans un carré de 24 unités centré (comme l'icône de la maquette)
    let k = size * 0.46 / 24.0;
    let o = rect.center() - vec2(11.5, 12.0) * k;
    let at = |x: f32, y: f32| o + vec2(x, y) * k;
    painter.line_segment([at(4.0, 12.0), at(18.0, 12.0)], s);
    painter.line_segment([at(13.0, 6.0), at(19.0, 12.0)], s);
    painter.line_segment([at(19.0, 12.0), at(13.0, 18.0)], s);
}

/// Nom de l'application.
pub fn brand(ui: &mut Ui, p: &Palette, size: f32) {
    ui.label(egui::RichText::new("SendDirect").font(title_font(size)).color(p.text));
}

/// Champ de saisie aux couleurs du thème.
pub fn field<'t>(text: &'t mut String, hint: &str, p: &Palette) -> egui::TextEdit<'t> {
    egui::TextEdit::singleline(text)
        .hint_text(egui::RichText::new(hint).color(with_alpha(p.muted, 170)))
        .margin(egui::Margin::symmetric(12, 10))
        .font(FontId::proportional(14.5))
}

#[cfg(test)]
mod tests {
    use super::*;
    use tf_core::HaloTheme;

    #[test]
    fn couleurs() {
        assert_eq!(luminance(Color32::BLACK), 0.0);
        assert!((luminance(Color32::WHITE) - 1.0).abs() < 1e-6);
        let (a, b) = (Color32::from_rgb(0, 100, 200), Color32::from_rgb(200, 0, 100));
        assert_eq!(mix(a, b, 0.0), a);
        assert_eq!(mix(a, b, 1.0), b);
        assert_eq!(mix(a, b, 0.5), Color32::from_rgb(100, 50, 150));
        assert_eq!(with_alpha(Color32::from_rgb(10, 20, 30), 0).a(), 0);
        assert_eq!(c3([1, 2, 3]), Color32::from_rgb(1, 2, 3));
    }

    #[test]
    fn boutons_lisibles_fond_sombre() {
        for c in [Color32::BLACK, Color32::from_rgb(20, 0, 60), Color32::from_rgb(0, 40, 0), Color32::from_rgb(103, 232, 249), Color32::WHITE] {
            assert!(luminance(readable(c)) >= 0.42 - 1e-3, "bouton trop sombre pour {c:?}");
            assert!(luminance(dark_enough(c)) <= 0.16 + 1e-2, "fond trop clair pour {c:?}");
        }
        let bright = Color32::from_rgb(103, 232, 249);
        assert_eq!(readable(bright), bright, "déjà lisible : inchangée");
        let dark = Color32::from_rgb(10, 10, 30);
        assert_eq!(dark_enough(dark), dark, "déjà sombre : inchangée");
    }

    #[test]
    fn themes_prets() {
        let names: std::collections::HashSet<&str> = THEMES.iter().map(|t| theme_name(*t)).collect();
        assert_eq!(names.len(), THEMES.len());
        for t in THEMES {
            let (p, scene) = preset(t);
            assert_eq!(scene.bg, p.bg);
            assert!(!scene.main.is_empty() && !scene.login.is_empty(), "{t:?} sans lueur");
            for h in preset_halos(t) {
                assert!((0.0..=1.0).contains(&h.x) && (0.0..=1.0).contains(&h.y) && h.size <= HALO_MAX, "{t:?} : {h:?}");
            }
        }
    }

    #[test]
    fn apparence_choisie() {
        let mut look = Look { mode: LookMode::Couleur, color: [220, 40, 40], ..Look::default() };
        let (p, scene) = resolve(Theme::Horizon, &look);
        assert!(scene.main.is_empty() && scene.login.is_empty(), "mode couleur : pas de halo");
        assert!(luminance(scene.bg) <= 0.17);
        assert!(luminance(p.accent) >= 0.41);
        // Thème personnel : l'accent vient du plus grand halo
        look.mode = LookMode::Halos;
        look.saved.push(HaloTheme { name: "x".into(), halos: vec![Halo { size: 100.0, color: [255, 0, 0], ..Halo::default() }, Halo { size: 900.0, color: [0, 255, 0], ..Halo::default() }] });
        look.custom = Some(0);
        let (p, scene) = resolve(Theme::Horizon, &look);
        assert_eq!(scene.main.len(), 2);
        assert!(p.accent.g() > p.accent.r(), "vert, la couleur du plus grand halo");
        // Thème personnel supprimé : retour au thème prêt
        look.custom = Some(5);
        let (_, scene) = resolve(Theme::Galaxie, &look);
        assert_eq!(scene.main.len(), preset_glows(Theme::Galaxie, false).len());
        // Aucun halo : accent par défaut, pas de panique
        let (p, _) = custom_scene(&[]);
        assert_eq!(p.accent, Color32::from_rgb(103, 232, 249));
    }

    #[test]
    fn theme_clair() {
        for color in [[37, 99, 235], [255, 255, 0], [255, 255, 255], [0, 0, 0], [94, 234, 212], [220, 40, 40]] {
            let look = Look { mode: LookMode::Clair, color, ..Look::default() };
            let (p, scene) = resolve(Theme::Horizon, &look);
            assert!(p.light, "palette claire");
            assert!(scene.login.is_empty() && scene.main.is_empty(), "pas de halos sur fond clair");
            assert_eq!(scene.bg, p.bg);
            assert!(luminance(p.bg) > 0.9 && luminance(p.surface) > 0.95, "fond clair");
            assert!(luminance(p.text) < 0.15 && luminance(p.muted) < 0.5, "texte foncé");
            // L'accent reste lisible sur le blanc, même choisi très clair
            assert!(luminance(p.accent) <= 0.42 + 1e-3, "{color:?} → {:?}", p.accent);
            // Texte des boutons lisible sur l'accent
            let gap = (luminance(p.accent) - luminance(p.on_accent)).abs();
            assert!(gap > 0.3, "{color:?} : écart {gap}");
        }
    }

    #[test]
    fn voile_selon_le_fond() {
        let dark = Palette::of(Theme::Horizon);
        let light = Palette::light(Color32::from_rgb(37, 99, 235));
        assert!(!dark.light);
        assert_eq!(dark.tint(12), Color32::from_white_alpha(12));
        assert_eq!(light.tint(12), Color32::from_black_alpha(12));
        assert_eq!(light.tint(0), Color32::TRANSPARENT);
        for t in THEMES {
            assert!(!Palette::of(t).light, "les thèmes de halos restent sombres");
        }
        let (p, _) = resolve(Theme::Aurore, &Look { mode: LookMode::Couleur, ..Look::default() });
        assert!(!p.light, "le mode Couleur reste sombre");
    }

    #[test]
    fn couleur_foncee() {
        // Déjà foncée : inchangée ; claire : assombrie en gardant sa teinte
        let blue = Color32::from_rgb(37, 99, 235);
        assert_eq!(deep(blue), blue);
        let y = deep(Color32::from_rgb(255, 230, 0));
        assert!(luminance(y) <= 0.42 + 1e-3);
        assert!(y.r() >= y.g() && y.g() > y.b(), "toujours jaune : {y:?}");
        assert!(luminance(deep(Color32::WHITE)) <= 0.42 + 1e-3);
        assert_eq!(deep(Color32::BLACK), Color32::BLACK);
    }
}
