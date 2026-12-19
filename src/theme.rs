use alacritty_terminal::term::color::Colors;
use alacritty_terminal::vte::ansi::{Color, NamedColor, Rgb};
use eframe::egui::Color32;

#[derive(Clone, Copy)]
pub struct Theme {
    pub id: &'static str,
    pub name: &'static str,
    pub is_light: bool,
    pub bg: Color32,
    pub fg: Color32,
    pub cursor: Color32,
    pub selection: Color32,
    pub ansi: [Color32; 16],
}

const THEMES: &[Theme] = &[
    Theme {
        id: "vscode-dark",
        name: "VS Code Dark+",
        is_light: false,
        bg: Color32::from_rgb(0x1e, 0x1e, 0x1e),
        fg: Color32::from_rgb(0xd4, 0xd4, 0xd4),
        cursor: Color32::from_rgb(0xf0, 0xf0, 0xf0),
        selection: Color32::from_rgba_unmultiplied_const(70, 120, 210, 100),
        ansi: [
            Color32::from_rgb(0x1e, 0x1e, 0x1e),
            Color32::from_rgb(0xcd, 0x31, 0x31),
            Color32::from_rgb(0x0d, 0xbc, 0x79),
            Color32::from_rgb(0xe5, 0xe5, 0x10),
            Color32::from_rgb(0x24, 0x72, 0xc8),
            Color32::from_rgb(0xbc, 0x3f, 0xbc),
            Color32::from_rgb(0x11, 0xa8, 0xcd),
            Color32::from_rgb(0xe5, 0xe5, 0xe5),
            Color32::from_rgb(0x66, 0x66, 0x66),
            Color32::from_rgb(0xf1, 0x4c, 0x4c),
            Color32::from_rgb(0x23, 0xd1, 0x8b),
            Color32::from_rgb(0xf5, 0xf5, 0x43),
            Color32::from_rgb(0x3b, 0x8e, 0xea),
            Color32::from_rgb(0xd6, 0x70, 0xd6),
            Color32::from_rgb(0x29, 0xb8, 0xdb),
            Color32::from_rgb(0xff, 0xff, 0xff),
        ],
    },
    Theme {
        id: "one-dark",
        name: "One Dark",
        is_light: false,
        bg: Color32::from_rgb(0x28, 0x2c, 0x34),
        fg: Color32::from_rgb(0xab, 0xb2, 0xbf),
        cursor: Color32::from_rgb(0x52, 0x8b, 0xff),
        selection: Color32::from_rgba_unmultiplied_const(62, 104, 175, 110),
        ansi: [
            Color32::from_rgb(0x28, 0x2c, 0x34),
            Color32::from_rgb(0xe0, 0x6c, 0x75),
            Color32::from_rgb(0x98, 0xc3, 0x79),
            Color32::from_rgb(0xe5, 0xc0, 0x7b),
            Color32::from_rgb(0x61, 0xaf, 0xef),
            Color32::from_rgb(0xc6, 0x78, 0xdd),
            Color32::from_rgb(0x56, 0xb6, 0xc2),
            Color32::from_rgb(0xdc, 0xdf, 0xe4),
            Color32::from_rgb(0x5c, 0x63, 0x70),
            Color32::from_rgb(0xe0, 0x6c, 0x75),
            Color32::from_rgb(0x98, 0xc3, 0x79),
            Color32::from_rgb(0xe5, 0xc0, 0x7b),
            Color32::from_rgb(0x61, 0xaf, 0xef),
            Color32::from_rgb(0xc6, 0x78, 0xdd),
            Color32::from_rgb(0x56, 0xb6, 0xc2),
            Color32::from_rgb(0xff, 0xff, 0xff),
        ],
    },
    Theme {
        id: "tokyo-night",
        name: "Tokyo Night",
        is_light: false,
        bg: Color32::from_rgb(0x1a, 0x1b, 0x26),
        fg: Color32::from_rgb(0xc0, 0xca, 0xf5),
        cursor: Color32::from_rgb(0xc0, 0xca, 0xf5),
        selection: Color32::from_rgba_unmultiplied_const(51, 70, 124, 140),
        ansi: [
            Color32::from_rgb(0x15, 0x16, 0x1e),
            Color32::from_rgb(0xf7, 0x76, 0x8e),
            Color32::from_rgb(0x9e, 0xce, 0x6a),
            Color32::from_rgb(0xe0, 0xaf, 0x68),
            Color32::from_rgb(0x7a, 0xa2, 0xf7),
            Color32::from_rgb(0xbb, 0x9a, 0xf7),
            Color32::from_rgb(0x7d, 0xcf, 0xff),
            Color32::from_rgb(0xa9, 0xb1, 0xd6),
            Color32::from_rgb(0x41, 0x48, 0x68),
            Color32::from_rgb(0xf7, 0x76, 0x8e),
            Color32::from_rgb(0x9e, 0xce, 0x6a),
            Color32::from_rgb(0xe0, 0xaf, 0x68),
            Color32::from_rgb(0x7a, 0xa2, 0xf7),
            Color32::from_rgb(0xbb, 0x9a, 0xf7),
            Color32::from_rgb(0x7d, 0xcf, 0xff),
            Color32::from_rgb(0xc0, 0xca, 0xf5),
        ],
    },
    Theme {
        id: "dracula",
        name: "Dracula",
        is_light: false,
        bg: Color32::from_rgb(0x28, 0x2a, 0x36),
        fg: Color32::from_rgb(0xf8, 0xf8, 0xf2),
        cursor: Color32::from_rgb(0xf8, 0xf8, 0xf2),
        selection: Color32::from_rgba_unmultiplied_const(98, 114, 164, 120),
        ansi: [
            Color32::from_rgb(0x21, 0x22, 0x2c),
            Color32::from_rgb(0xff, 0x55, 0x55),
            Color32::from_rgb(0x50, 0xfa, 0x7b),
            Color32::from_rgb(0xf1, 0xfa, 0x8c),
            Color32::from_rgb(0xbd, 0x93, 0xf9),
            Color32::from_rgb(0xff, 0x79, 0xc6),
            Color32::from_rgb(0x8b, 0xe9, 0xfd),
            Color32::from_rgb(0xf8, 0xf8, 0xf2),
            Color32::from_rgb(0x62, 0x72, 0xa4),
            Color32::from_rgb(0xff, 0x6e, 0x6e),
            Color32::from_rgb(0x69, 0xff, 0x94),
            Color32::from_rgb(0xff, 0xff, 0xa5),
            Color32::from_rgb(0xd6, 0xac, 0xff),
            Color32::from_rgb(0xff, 0x92, 0xdf),
            Color32::from_rgb(0xa4, 0xff, 0xff),
            Color32::from_rgb(0xff, 0xff, 0xff),
        ],
    },
    Theme {
        id: "nord",
        name: "Nord",
        is_light: false,
        bg: Color32::from_rgb(0x2e, 0x34, 0x40),
        fg: Color32::from_rgb(0xd8, 0xde, 0xe9),
        cursor: Color32::from_rgb(0xd8, 0xde, 0xe9),
        selection: Color32::from_rgba_unmultiplied_const(76, 86, 106, 140),
        ansi: [
            Color32::from_rgb(0x3b, 0x42, 0x52),
            Color32::from_rgb(0xbf, 0x61, 0x6a),
            Color32::from_rgb(0xa3, 0xbe, 0x8c),
            Color32::from_rgb(0xeb, 0xcb, 0x8b),
            Color32::from_rgb(0x81, 0xa1, 0xc1),
            Color32::from_rgb(0xb4, 0x8e, 0xad),
            Color32::from_rgb(0x88, 0xc0, 0xd0),
            Color32::from_rgb(0xe5, 0xe9, 0xf0),
            Color32::from_rgb(0x4c, 0x56, 0x6a),
            Color32::from_rgb(0xbf, 0x61, 0x6a),
            Color32::from_rgb(0xa3, 0xbe, 0x8c),
            Color32::from_rgb(0xeb, 0xcb, 0x8b),
            Color32::from_rgb(0x81, 0xa1, 0xc1),
            Color32::from_rgb(0xb4, 0x8e, 0xad),
            Color32::from_rgb(0x8f, 0xbc, 0xbb),
            Color32::from_rgb(0xec, 0xef, 0xf4),
        ],
    },
    Theme {
        id: "solarized-light",
        name: "Solarized Light",
        is_light: true,
        bg: Color32::from_rgb(0xfd, 0xf6, 0xe3),
        fg: Color32::from_rgb(0x58, 0x6e, 0x75),
        cursor: Color32::from_rgb(0x58, 0x6e, 0x75),
        selection: Color32::from_rgba_unmultiplied_const(38, 139, 210, 75),
        ansi: [
            Color32::from_rgb(0x07, 0x36, 0x42),
            Color32::from_rgb(0xdc, 0x32, 0x2f),
            Color32::from_rgb(0x85, 0x99, 0x00),
            Color32::from_rgb(0xb5, 0x89, 0x00),
            Color32::from_rgb(0x26, 0x8b, 0xd2),
            Color32::from_rgb(0xd3, 0x36, 0x82),
            Color32::from_rgb(0x2a, 0xa1, 0x98),
            Color32::from_rgb(0xee, 0xe8, 0xd5),
            Color32::from_rgb(0x65, 0x7b, 0x83),
            Color32::from_rgb(0xcb, 0x4b, 0x16),
            Color32::from_rgb(0x58, 0x6e, 0x75),
            Color32::from_rgb(0x65, 0x7b, 0x83),
            Color32::from_rgb(0x83, 0x94, 0x96),
            Color32::from_rgb(0x6c, 0x71, 0xc4),
            Color32::from_rgb(0x93, 0xa1, 0xa1),
            Color32::from_rgb(0xfd, 0xf6, 0xe3),
        ],
    },
];

pub fn all() -> &'static [Theme] {
    THEMES
}

pub fn by_id(id: &str) -> &'static Theme {
    THEMES
        .iter()
        .find(|t| t.id == id)
        .unwrap_or(&THEMES[0])
}

fn rgb_to_color(rgb: Rgb) -> Color32 {
    Color32::from_rgb(rgb.r, rgb.g, rgb.b)
}

pub fn dim(color: Color32) -> Color32 {
    Color32::from_rgb(
        (color.r() as f32 * 0.55) as u8,
        (color.g() as f32 * 0.55) as u8,
        (color.b() as f32 * 0.55) as u8,
    )
}

impl Theme {
    fn named_color(&self, named: NamedColor, bold: bool) -> Color32 {
        match named {
            NamedColor::Foreground | NamedColor::BrightForeground => self.fg,
            NamedColor::Background => self.bg,
            NamedColor::Cursor => self.cursor,
            NamedColor::DimForeground => dim(self.fg),
            _ => {
                let idx = named as usize;
                if idx < 16 {
                    if bold && idx < 8 {
                        self.ansi[idx + 8]
                    } else {
                        self.ansi[idx]
                    }
                } else if (NamedColor::DimBlack as usize..=NamedColor::DimWhite as usize)
                    .contains(&idx)
                {
                    dim(self.ansi[idx - NamedColor::DimBlack as usize])
                } else {
                    self.fg
                }
            }
        }
    }

    fn indexed_color(&self, index: u8, colors: &Colors) -> Color32 {
        if let Some(rgb) = colors[index as usize] {
            return rgb_to_color(rgb);
        }
        if index < 16 {
            return self.ansi[index as usize];
        }
        if index < 232 {
            const LEVELS: [u8; 6] = [0, 95, 135, 175, 215, 255];
            let idx = (index - 16) as usize;
            let r = idx / 36;
            let g = (idx / 6) % 6;
            let b = idx % 6;
            return Color32::from_rgb(LEVELS[r], LEVELS[g], LEVELS[b]);
        }
        let v = 8 + (index - 232) * 10;
        Color32::from_rgb(v, v, v)
    }

    pub fn resolve(&self, color: Color, colors: &Colors, bold: bool) -> Color32 {
        match color {
            Color::Named(named) => self.named_color(named, bold),
            Color::Spec(rgb) => rgb_to_color(rgb),
            Color::Indexed(index) => {
                if bold && index < 8 {
                    self.indexed_color(index + 8, colors)
                } else {
                    self.indexed_color(index, colors)
                }
            }
        }
    }
}
