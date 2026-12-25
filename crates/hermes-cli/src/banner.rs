/// Brand name in every banner tier. `(Rust)` is the one intended difference
/// from the reference TUI.
pub const BRAND_NAME: &str = "Hermes Agent (Rust)";

/// Narrow tier name: the reference drops to its first word (`Hermes`), the
/// Rust TUI keeps the marker.
pub const BRAND_NAME_SHORT: &str = "Hermes (Rust)";

pub fn startup_banner() -> &'static str {
    BRAND_NAME
}

// One tagline at every width: the vendor name was dropped by request, and
// "Messenger of the Digital Gods" (30 glyphs) fits the narrowest text tier.
const TAGLINE: &str = "Messenger of the Digital Gods";

// Width thresholds from the reference `branding.tsx`: hide below 34 (:62),
// compact from 58 (:63), full name from 52.
const HIDE_BELOW: usize = 34;
const COMPACT_FROM: usize = 58;
const NAME_FULL_FROM: usize = 52;

/// Which banner tier fits the terminal width, mirroring `Banner` in
/// `branding.tsx:106-195`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BannerMode {
    /// Too narrow: draw nothing.
    Hidden,
    /// `☤ name` and `☤ tagline` text rows.
    Text,
    /// Three-rule compact banner: rule with the name, centered tagline, rule.
    Compact,
    /// Full block-letter logo art plus the tagline.
    Full,
}

/// Everything the banner needs to draw at one width.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BannerPlan {
    pub mode: BannerMode,
    /// Name row; `None` when hidden or when the full art is shown.
    pub name: Option<&'static str>,
    /// Tagline row; empty when hidden.
    pub tagline: &'static str,
}

/// Palette slot per art row: `[primary, accent, border, muted]` (banner.ts:77).
pub const LOGO_GRADIENT: [usize; 6] = [0, 0, 1, 1, 2, 2];
pub const CADUCEUS_GRADIENT: [usize; 15] = [2, 2, 1, 1, 0, 0, 1, 1, 2, 2, 3, 3, 3, 3, 3];

/// Longest line of `lines`, in glyphs. The art has only single-width glyphs,
/// so the char count is the display width.
pub fn art_width(lines: &[&str]) -> usize {
    lines
        .iter()
        .map(|line| line.chars().count())
        .max()
        .unwrap_or(0)
}

pub fn logo_width() -> usize {
    art_width(&LOGO)
}

pub fn caduceus_width() -> usize {
    art_width(&CADUCEUS)
}

/// Banner tier for `cols` terminal columns.
pub fn banner_mode(cols: usize) -> BannerMode {
    if cols < HIDE_BELOW {
        BannerMode::Hidden
    } else if cols >= logo_width() + 2 {
        BannerMode::Full
    } else if cols >= COMPACT_FROM {
        BannerMode::Compact
    } else {
        BannerMode::Text
    }
}

/// Name row for `cols`: full brand from 52 columns, short form below, full
/// brand in the compact tier, none when hidden or showing the full art.
pub fn banner_name(cols: usize) -> Option<&'static str> {
    match banner_mode(cols) {
        BannerMode::Hidden | BannerMode::Full => None,
        BannerMode::Compact => Some(BRAND_NAME),
        BannerMode::Text if cols >= NAME_FULL_FROM => Some(BRAND_NAME),
        BannerMode::Text => Some(BRAND_NAME_SHORT),
    }
}

/// Tagline row for `cols`: empty when hidden, the same line in every
/// visible tier.
pub fn banner_tagline(cols: usize) -> &'static str {
    match banner_mode(cols) {
        BannerMode::Hidden => "",
        _ => TAGLINE,
    }
}

pub fn banner_plan(cols: usize) -> BannerPlan {
    BannerPlan {
        mode: banner_mode(cols),
        name: banner_name(cols),
        tagline: banner_tagline(cols),
    }
}

// Art from Nous Research's Hermes Agent, ui-tui/src/banner.ts, under MIT.
pub(crate) const LOGO: [&str; 6] = [
    "██╗  ██╗███████╗██████╗ ███╗   ███╗███████╗███████╗       █████╗  ██████╗ ███████╗███╗   ██╗████████╗",
    "██║  ██║██╔════╝██╔══██╗████╗ ████║██╔════╝██╔════╝      ██╔══██╗██╔════╝ ██╔════╝████╗  ██║╚══██╔══╝",
    "███████║█████╗  ██████╔╝██╔████╔██║█████╗  ███████╗█████╗███████║██║  ███╗█████╗  ██╔██╗ ██║   ██║   ",
    "██╔══██║██╔══╝  ██╔══██╗██║╚██╔╝██║██╔══╝  ╚════██║╚════╝██╔══██║██║   ██║██╔══╝  ██║╚██╗██║   ██║   ",
    "██║  ██║███████╗██║  ██║██║ ╚═╝ ██║███████╗███████║      ██║  ██║╚██████╔╝███████╗██║ ╚████║   ██║   ",
    "╚═╝  ╚═╝╚══════╝╚═╝  ╚═╝╚═╝     ╚═╝╚══════╝╚══════╝      ╚═╝  ╚═╝ ╚═════╝ ╚══════╝╚═╝  ╚═══╝   ╚═╝   ",
];

pub(crate) const CADUCEUS: [&str; 15] = [
    "⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀⢀⣀⡀⠀⣀⣀⠀⢀⣀⡀⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀",
    "⠀⠀⠀⠀⠀⠀⢀⣠⣴⣾⣿⣿⣇⠸⣿⣿⠇⣸⣿⣿⣷⣦⣄⡀⠀⠀⠀⠀⠀⠀",
    "⠀⢀⣠⣴⣶⠿⠋⣩⡿⣿⡿⠻⣿⡇⢠⡄⢸⣿⠟⢿⣿⢿⣍⠙⠿⣶⣦⣄⡀⠀",
    "⠀⠀⠉⠉⠁⠶⠟⠋⠀⠉⠀⢀⣈⣁⡈⢁⣈⣁⡀⠀⠉⠀⠙⠻⠶⠈⠉⠉⠀⠀",
    "⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀⣴⣿⡿⠛⢁⡈⠛⢿⣿⣦⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀",
    "⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀⠿⣿⣦⣤⣈⠁⢠⣴⣿⠿⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀",
    "⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀⠈⠉⠻⢿⣿⣦⡉⠁⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀",
    "⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀⠘⢷⣦⣈⠛⠃⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀",
    "⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀⢠⣴⠦⠈⠙⠿⣦⡄⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀",
    "⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀⠸⣿⣤⡈⠁⢤⣿⠇⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀",
    "⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀⠉⠛⠷⠄⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀",
    "⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀⢀⣀⠑⢶⣄⡀⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀",
    "⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀⣿⠁⢰⡆⠈⡿⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀",
    "⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀⠈⠳⠈⣡⠞⠁⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀",
    "⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀⠈⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀",
];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn startup_banner_keeps_the_rust_marker() {
        assert_eq!(startup_banner(), "Hermes Agent (Rust)");
    }

    #[test]
    fn art_widths_are_uniform_and_match_the_reference() {
        assert!(LOGO.iter().all(|line| line.chars().count() == logo_width()));
        assert!(CADUCEUS
            .iter()
            .all(|line| line.chars().count() == caduceus_width()));
        // LOGO_ART lines are 101 glyphs, CADUCEUS_ART lines 30 (banner.ts:46-71).
        assert_eq!(logo_width(), 101);
        assert_eq!(caduceus_width(), 30);
    }

    #[test]
    fn mode_thresholds_match_the_reference() {
        assert_eq!(banner_mode(1), BannerMode::Hidden);
        assert_eq!(banner_mode(33), BannerMode::Hidden);
        assert_eq!(banner_mode(34), BannerMode::Text);
        assert_eq!(banner_mode(57), BannerMode::Text);
        assert_eq!(banner_mode(58), BannerMode::Compact);
        assert_eq!(banner_mode(80), BannerMode::Compact);
        assert_eq!(banner_mode(logo_width() + 1), BannerMode::Compact);
        assert_eq!(banner_mode(logo_width() + 2), BannerMode::Full);
    }

    #[test]
    fn name_is_full_from_52_columns_else_first_word() {
        assert_eq!(banner_name(34), Some("Hermes (Rust)"));
        assert_eq!(banner_name(51), Some("Hermes (Rust)"));
        assert_eq!(banner_name(52), Some("Hermes Agent (Rust)"));
        // The compact tier always shows the full brand name.
        assert_eq!(banner_name(58), Some("Hermes Agent (Rust)"));
        // No name row in the hidden tier or next to the full art.
        assert_eq!(banner_name(33), None);
        assert_eq!(banner_name(logo_width() + 2), None);
    }

    #[test]
    fn tagline_is_the_same_in_every_visible_tier() {
        assert_eq!(banner_tagline(33), "");
        for cols in 34..=200 {
            assert_eq!(
                banner_tagline(cols),
                "Messenger of the Digital Gods",
                "cols {cols}"
            );
        }
        assert!(!banner_tagline(80).contains("Nous"));
    }

    #[test]
    fn gradients_match_the_art() {
        assert_eq!(LOGO_GRADIENT.len(), LOGO.len());
        assert_eq!(CADUCEUS_GRADIENT.len(), CADUCEUS.len());
        assert_eq!(LOGO_GRADIENT.len(), 6);
        assert_eq!(CADUCEUS_GRADIENT.len(), 15);
        // Slots index [primary, accent, border, muted].
        assert!(LOGO_GRADIENT
            .iter()
            .chain(CADUCEUS_GRADIENT.iter())
            .all(|&slot| slot < 4));
    }

    #[test]
    fn every_visible_name_keeps_the_rust_marker() {
        for cols in 0..=200 {
            if let Some(name) = banner_name(cols) {
                assert!(name.contains("Rust"), "cols {cols}: {name}");
            }
        }
    }

    #[test]
    fn plan_bundles_the_tier_pieces() {
        let plan = banner_plan(80);
        assert_eq!(plan.mode, BannerMode::Compact);
        assert_eq!(plan.name, Some(BRAND_NAME));
        assert_eq!(plan.tagline, TAGLINE);

        let hidden = banner_plan(10);
        assert_eq!(hidden.mode, BannerMode::Hidden);
        assert_eq!(hidden.name, None);
        assert_eq!(hidden.tagline, "");
    }
}
