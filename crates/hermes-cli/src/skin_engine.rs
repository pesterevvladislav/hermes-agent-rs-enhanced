use ratatui::style::Color;

use crate::theme::{to_ansi256, Theme, ThemeColors};

pub fn resolve_theme(name: &str) -> Theme {
    match name {
        "light" => crate::theme::light_theme(),
        _ => Theme::default(),
    }
}

/// The TUI theme for this process: `display.skin` / `display.theme` from the
/// config win over the terminal environment. A name that is not a built-in
/// theme is loaded from `~/.hermes/themes/<name>.{json,toml,yaml}`.
pub(crate) fn startup_theme(display: &hermes_config::DisplaySettings) -> Theme {
    configured_theme(display).unwrap_or_else(terminal_theme)
}

fn configured_theme(display: &hermes_config::DisplaySettings) -> Option<Theme> {
    let name = display
        .skin
        .as_deref()
        .or(display.theme.as_deref())
        .map(str::trim)
        .filter(|name| !name.is_empty())?;
    match name.to_ascii_lowercase().as_str() {
        "default" | "dark" => return Some(Theme::default()),
        "light" => return Some(crate::theme::light_theme()),
        _ => {}
    }
    let directory = hermes_config::hermes_home().join("themes");
    ["json", "toml", "yaml"].iter().find_map(|extension| {
        let path = directory.join(format!("{name}.{extension}"));
        if path.is_file() {
            Theme::load_theme(&path).ok()
        } else {
            None
        }
    })
}

pub(crate) fn terminal_theme() -> Theme {
    let get = |name: &str| std::env::var(name).unwrap_or_default();
    let light = light_terminal(
        &get("HERMES_TUI_LIGHT"),
        &get("HERMES_TUI_THEME"),
        &get("HERMES_TUI_BACKGROUND"),
        &get("COLORFGBG"),
        &get("TERM_PROGRAM"),
    );
    resolve_theme(if light { "light" } else { "dark" })
}

fn light_terminal(
    flag: &str,
    name: &str,
    background: &str,
    colorfgbg: &str,
    terminal: &str,
) -> bool {
    match flag.trim().to_ascii_lowercase().as_str() {
        "1" | "true" | "yes" | "on" => return true,
        "0" | "false" | "no" | "off" => return false,
        _ => {}
    }
    match name.trim().to_ascii_lowercase().as_str() {
        "light" => return true,
        "dark" => return false,
        _ => {}
    }
    if let Color::Rgb(r, g, b) = ThemeColors::parse_color(background.trim()) {
        let srgb = |channel| {
            let fraction = f64::from(channel) / 255.0;
            if fraction <= 0.04045 {
                fraction / 12.92
            } else {
                ((fraction + 0.055) / 1.055).powf(2.4)
            }
        };
        return 0.2126 * srgb(r) + 0.7152 * srgb(g) + 0.0722 * srgb(b) >= 0.6;
    }
    if let Ok(index @ 0..=15) = colorfgbg
        .trim()
        .rsplit(';')
        .next()
        .unwrap_or("")
        .parse::<u8>()
    {
        return matches!(index, 7 | 15);
    }
    terminal.trim() == "Apple_Terminal"
}

/// The reference's ANSI-256 fallback condition (theme.ts:766-771): Apple
/// Terminal, a light terminal, and no truecolor advertised after the startup
/// adjustment (`forceTruecolor.ts`). Other terminals keep truecolor even if
/// they only advertise 256 colors.
pub(super) fn uses_indexed_light_colors(theme: &Theme) -> bool {
    let get = |name: &str| std::env::var(name).unwrap_or_default();
    let terminal = get("TERM_PROGRAM");
    let (colorterm, force_color) = effective_color_env(
        &terminal,
        &get("COLORTERM"),
        &get("FORCE_COLOR"),
        &get("HERMES_TUI_TRUECOLOR"),
        std::env::var_os("NO_COLOR").is_some(),
    );
    theme.name == "light"
        && terminal.trim() == "Apple_Terminal"
        && !advertised_truecolor(&colorterm, &force_color)
}

/// Whether the terminal advertises 24-bit color (`forceTruecolor.ts:24-29`).
fn advertised_truecolor(colorterm: &str, force_color: &str) -> bool {
    matches!(
        colorterm.trim().to_ascii_lowercase().as_str(),
        "truecolor" | "24bit"
    ) || force_color.trim() == "3"
}

/// `COLORTERM`/`FORCE_COLOR` after the reference's startup step
/// (`forceTruecolor.ts:12-58`): `HERMES_TUI_TRUECOLOR` forces truecolor unless
/// `NO_COLOR` is set, and Terminal.app's unreliable truecolor advertisement is
/// removed unless it was forced.
fn effective_color_env(
    term_program: &str,
    colorterm: &str,
    force_color: &str,
    override_flag: &str,
    no_color_set: bool,
) -> (String, String) {
    let override_flag = override_flag.trim().to_ascii_lowercase();
    let force = if matches!(override_flag.as_str(), "0" | "false" | "no" | "off") || no_color_set {
        false
    } else {
        matches!(override_flag.as_str(), "1" | "true" | "yes" | "on")
    };
    if force {
        let colorterm = if colorterm.trim().is_empty() {
            "truecolor"
        } else {
            colorterm
        };
        return (colorterm.to_string(), "3".to_string());
    }
    if term_program.trim() == "Apple_Terminal" && advertised_truecolor(colorterm, force_color) {
        return (String::new(), String::new());
    }
    (colorterm.to_string(), force_color.to_string())
}

pub(super) fn indexed_color(color: Color) -> Color {
    match color {
        Color::Rgb(r, g, b) => Color::Indexed(to_ansi256((r, g, b))),
        other => other,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn configured_theme_takes_precedence_over_terminal_defaults() {
        assert!(!light_terminal(
            "off",
            "light",
            "#fff",
            "0;15",
            "Apple_Terminal"
        ));
        assert!(light_terminal(
            "",
            "light",
            "#000",
            "15;0",
            "Apple_Terminal"
        ));
        assert!(!light_terminal("", "", "#000", "0;15", "Apple_Terminal"));
        assert!(!light_terminal("", "", "", "15;0", "Apple_Terminal"));
        assert!(light_terminal("", "", "", "", "Apple_Terminal"));
        assert_eq!(
            indexed_color(Color::Rgb(138, 138, 138)),
            Color::Indexed(245)
        );
    }

    #[test]
    fn configured_skin_picks_a_builtin_theme() {
        let display = hermes_config::DisplaySettings {
            skin: Some("light".into()),
            ..Default::default()
        };
        assert_eq!(configured_theme(&display).unwrap().name, "light");
        let display = hermes_config::DisplaySettings {
            theme: Some("default".into()),
            ..Default::default()
        };
        assert_eq!(configured_theme(&display).unwrap().name, "dark");
        assert!(configured_theme(&hermes_config::DisplaySettings::default()).is_none());
    }

    #[test]
    fn truecolor_env_follows_the_reference_startup_step() {
        // Terminal.app's truecolor advertisement is dropped unless forced.
        assert_eq!(
            effective_color_env("Apple_Terminal", "truecolor", "", "", false),
            (String::new(), String::new())
        );
        // FORCE_COLOR=3 counts as advertised and is dropped too.
        assert_eq!(
            effective_color_env("Apple_Terminal", "", "3", "", false),
            (String::new(), String::new())
        );
        // An explicit opt-in keeps (or sets) truecolor.
        assert_eq!(
            effective_color_env("Apple_Terminal", "truecolor", "", "1", false),
            ("truecolor".to_string(), "3".to_string())
        );
        assert_eq!(
            effective_color_env("Apple_Terminal", "", "", "yes", false),
            ("truecolor".to_string(), "3".to_string())
        );
        // NO_COLOR or an explicit off disables the force.
        assert_eq!(
            effective_color_env("Apple_Terminal", "truecolor", "", "1", true),
            (String::new(), String::new())
        );
        assert_eq!(
            effective_color_env("xterm", "", "", "0", false),
            (String::new(), String::new())
        );
        // Other terminals keep what they advertise.
        assert_eq!(
            effective_color_env("xterm", "24bit", "", "", false),
            ("24bit".to_string(), String::new())
        );
        assert!(advertised_truecolor("24bit", ""));
        assert!(advertised_truecolor("", "3"));
        assert!(!advertised_truecolor("", "1"));
    }
}
