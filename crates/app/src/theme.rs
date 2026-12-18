//! The two retro themes. Values match the spec's token table.

use gpui::{Rgba, rgb};

pub const FONT: &str = "Departure Mono";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ThemeKind {
    Platinum,
    Graphite,
}

#[derive(Clone, Copy, Debug)]
pub struct Theme {
    pub kind: ThemeKind,
    pub bg: Rgba,
    pub panel: Rgba,
    pub ink: Rgba,
    pub dim: Rgba,
    pub accent: Rgba,
    pub danger: Rgba,
    pub border: Rgba,
    /// Text drawn on top of an owner colour.
    pub on_color: Rgba,
    /// Text drawn on top of the accent colour.
    pub on_accent: Rgba,
    pub owners: [Rgba; 6],
}

impl Theme {
    pub fn platinum() -> Self {
        Theme {
            kind: ThemeKind::Platinum,
            bg: rgb(0xD9D6CF),
            panel: rgb(0xEFECE6),
            ink: rgb(0x141414),
            dim: rgb(0x5C5A55),
            accent: rgb(0x2F4FB5),
            danger: rgb(0xB3261E),
            border: rgb(0x141414),
            on_color: rgb(0xEFECE6),
            on_accent: rgb(0xEFECE6),
            owners: [
                rgb(0x2F4FB5), // developer
                rgb(0xC4622D), // cache
                rgb(0x3E8E5A), // apps
                rgb(0x8B4BB0), // projects
                rgb(0x9C7A1E), // personal
                rgb(0x5C5A55), // system / unknown
            ],
        }
    }

    /// Dark theme: warm off-white type on graphite; colour only where it means something.
    pub fn graphite() -> Self {
        Theme {
            kind: ThemeKind::Graphite,
            bg: rgb(0x161616),
            panel: rgb(0x1F1F1E),
            ink: rgb(0xE4E0D7),
            dim: rgb(0x8E8A81),
            accent: rgb(0x8DB4FF),
            danger: rgb(0xFF7A6B),
            border: rgb(0x45433F),
            on_color: rgb(0x161616),
            on_accent: rgb(0x161616),
            owners: [
                rgb(0x8DB4FF), // blue
                rgb(0x86D7A0), // green
                rgb(0xE5C76B), // yellow
                rgb(0xC9A2F2), // violet
                rgb(0xF29E8B), // coral
                rgb(0x6E6B65), // grey: unattributed / system
            ],
        }
    }

    pub fn toggled(self) -> Self {
        match self.kind {
            ThemeKind::Platinum => Theme::graphite(),
            ThemeKind::Graphite => Theme::platinum(),
        }
    }

    pub fn name(&self) -> &'static str {
        match self.kind {
            ThemeKind::Platinum => "PLATINUM",
            ThemeKind::Graphite => "GRAPHITE",
        }
    }
}
