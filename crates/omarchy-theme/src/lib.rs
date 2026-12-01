//! Omarchy theme files, without a UI dependency.
//!
//! Omarchy writes the active theme to
//! `~/.local/state/omarchy/current/theme/{colors,shell}.toml` (or the XDG
//! equivalents, or `~/.config/omarchy/...` on older installs). The colours are a
//! flat `key = value` subset of TOML; `shell.toml` carries the desktop's font
//! size and other shell settings.
//!
//! This crate reads those files, discovers them, and watches them for changes. It
//! deliberately knows nothing about egui: each app maps [`Rgba`] into its own
//! palette type, so apps on different egui versions can share it unchanged.
//!
//! Everything degrades gracefully: a missing or unreadable file is `None`, never
//! an error, and the watcher keeps the last text it managed to read.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

/// How often a caller should poll; no other filesystem work belongs in a paint path.
pub const POLL_INTERVAL: Duration = Duration::from_secs(1);

/// A colour from the theme file. Alpha is `255` for the six-digit form.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Rgba(pub u8, pub u8, pub u8, pub u8);

impl Rgba {
    pub const fn rgb(r: u8, g: u8, b: u8) -> Self {
        Rgba(r, g, b, 255)
    }
}

/// Parses the flat `key = value` subset of TOML Omarchy uses, including
/// `[section]` prefixes (`font.base-size`).
pub fn parse_pairs(text: &str) -> BTreeMap<String, String> {
    let mut map = BTreeMap::new();
    let mut section = String::new();

    for raw in text.lines() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }

        if line.starts_with('[') && line.ends_with(']') {
            section = line[1..line.len() - 1].trim().to_string();
            continue;
        }

        let Some((key, value)) = line.split_once('=') else {
            continue;
        };

        let key = key.trim();
        if key.is_empty() {
            continue;
        }

        let value = value.trim().trim_matches('"').trim_matches('\'');
        let full_key = if section.is_empty() {
            key.to_string()
        } else {
            format!("{}.{}", section, key)
        };
        map.insert(full_key, value.to_string());
    }

    map
}

/// Parses `#rgb`, `#rrggbb` and `#rrggbbaa` (the `#` is optional).
pub fn parse_hex(value: &str) -> Option<Rgba> {
    let hex = value.trim().strip_prefix('#').unwrap_or(value.trim());
    let digits: Vec<u8> = hex
        .chars()
        .map(|c| c.to_digit(16).map(|d| d as u8))
        .collect::<Option<_>>()?;

    match digits.len() {
        3 => Some(Rgba::rgb(digits[0] * 17, digits[1] * 17, digits[2] * 17)),
        6 => Some(Rgba::rgb(
            digits[0] * 16 + digits[1],
            digits[2] * 16 + digits[3],
            digits[4] * 16 + digits[5],
        )),
        8 => Some(Rgba(
            digits[0] * 16 + digits[1],
            digits[2] * 16 + digits[3],
            digits[4] * 16 + digits[5],
            digits[6] * 16 + digits[7],
        )),
        _ => None,
    }
}

/// `shell.toml`'s `[font] base-size`, when it is a positive number.
pub fn base_size(text: &str) -> Option<f32> {
    parse_pairs(text)
        .get("font.base-size")
        .and_then(|value| value.parse::<f32>().ok())
        .filter(|size| *size > 0.0)
}

/// The theme files an app reads: `colors.toml` and, when it exists, its sibling `shell.toml`.
#[derive(Clone, Debug)]
pub struct ThemeFiles {
    pub colors: PathBuf,
    pub shell: Option<PathBuf>,
}

/// Finds the theme files: an explicit `colors.toml` first, then the XDG state
/// dir, then the older config dir. `explicit` is the path itself, not the dir,
/// so an app can keep its own environment-variable override.
pub fn discover(explicit: Option<&Path>) -> Option<ThemeFiles> {
    let colors = explicit
        .filter(|path| path.is_file())
        .map(Path::to_path_buf)
        .or_else(|| {
            state_dir()
                .map(|dir| dir.join("omarchy/current/theme/colors.toml"))
                .filter(|path| path.is_file())
        })
        .or_else(|| {
            config_dir()
                .map(|dir| dir.join("omarchy/current/theme/colors.toml"))
                .filter(|path| path.is_file())
        })?;

    let shell = colors
        .with_file_name("shell.toml")
        .is_file()
        .then(|| colors.with_file_name("shell.toml"));

    Some(ThemeFiles { colors, shell })
}

/// What changed since the last poll. The text is included so a caller never has
/// to read the files again.
#[derive(Debug, Default)]
pub struct Changed {
    pub colors: Option<String>,
    pub shell: Option<String>,
}

/// Watches the theme files by modification time. A `None` timestamp during an
/// atomic theme swap means "no change yet", so the caller keeps the last palette.
pub struct Watcher {
    files: ThemeFiles,
    colors_mtime: Option<SystemTime>,
    shell_mtime: Option<SystemTime>,
}

impl Watcher {
    pub fn new(files: ThemeFiles) -> Self {
        let colors_mtime = mtime(&files.colors);
        let shell_mtime = files.shell.as_deref().and_then(mtime);
        Self {
            files,
            colors_mtime,
            shell_mtime,
        }
    }

    pub fn files(&self) -> &ThemeFiles {
        &self.files
    }

    pub fn read_colors(&self) -> Option<String> {
        fs::read_to_string(&self.files.colors).ok()
    }

    pub fn read_shell(&self) -> Option<String> {
        self.files
            .shell
            .as_deref()
            .and_then(|path| fs::read_to_string(path).ok())
    }

    /// Returns the new text of whichever file changed. Unreadable files change
    /// nothing, so a half-written theme never clears the palette.
    pub fn poll(&mut self) -> Changed {
        let mut changed = Changed::default();

        let modified = mtime(&self.files.colors);
        if modified.is_some() && modified != self.colors_mtime {
            if let Ok(text) = fs::read_to_string(&self.files.colors) {
                self.colors_mtime = modified;
                changed.colors = Some(text);
            }
        }

        if let Some(path) = self.files.shell.as_deref() {
            let modified = mtime(path);
            if modified != self.shell_mtime {
                if let Ok(text) = fs::read_to_string(path) {
                    self.shell_mtime = modified;
                    changed.shell = Some(text);
                }
            }
        }

        changed
    }
}

fn mtime(path: &Path) -> Option<SystemTime> {
    fs::metadata(path)
        .ok()
        .and_then(|meta| meta.modified().ok())
}

fn state_dir() -> Option<PathBuf> {
    std::env::var_os("XDG_STATE_HOME")
        .map(PathBuf::from)
        .or_else(|| home_dir().map(|home| home.join(".local/state")))
}

fn config_dir() -> Option<PathBuf> {
    std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .or_else(|| home_dir().map(|home| home.join(".config")))
}

fn home_dir() -> Option<PathBuf> {
    std::env::var_os("HOME")
        .map(PathBuf::from)
        .filter(|path| !path.as_os_str().is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;

    const EVERFOREST: &str = r##"
mode = "dark"

accent = "#7fbbb3"
selection = "#3d484d"
muted = "#475258"

background = "#2d353b"
dark_background = "#21272c"
darker_background = "#181d20"
lighter_background = "#343f44"

foreground = "#d3c6aa"
dark_foreground = "#4f585e"
light_foreground = "#9da9a0"
bright_foreground = "#d3c6aa"

red = "#e67e80"
yellow = "#dbbc7f"
orange = "#e09d7f"
green = "#a7c080"
cyan = "#83c092"
blue = "#7fbbb3"
magenta = "#d699b6"
brown = "#704e3f"
"##;

    #[test]
    fn hex_forms() {
        assert_eq!(parse_hex("#fff"), Some(Rgba::rgb(255, 255, 255)));
        assert_eq!(parse_hex("#2d353b"), Some(Rgba::rgb(0x2d, 0x35, 0x3b)));
        assert_eq!(parse_hex("#7fbbb380"), Some(Rgba(0x7f, 0xbb, 0xb3, 0x80)));
        assert_eq!(parse_hex("2d353b"), Some(Rgba::rgb(0x2d, 0x35, 0x3b)));
        assert_eq!(parse_hex("nope"), None);
        assert_eq!(parse_hex("#12345"), None);
    }

    #[test]
    fn sections_and_quotes() {
        let map = parse_pairs("[font]\nbase-size = 12\n[controls]\nnormal-fill-alpha = 0.04");
        assert_eq!(map.get("font.base-size").map(String::as_str), Some("12"));
        assert_eq!(
            map.get("controls.normal-fill-alpha").map(String::as_str),
            Some("0.04")
        );

        let map = parse_pairs("mode = \"light\"\n# comment\naccent = '#abcdef'");
        assert_eq!(map.get("mode").map(String::as_str), Some("light"));
        assert_eq!(map.get("accent").map(String::as_str), Some("#abcdef"));
    }

    #[test]
    fn theme_colours() {
        let map = parse_pairs(EVERFOREST);
        let colour = |key: &str| map.get(key).and_then(|hex| parse_hex(hex));
        assert_eq!(colour("accent"), Some(Rgba::rgb(0x7f, 0xbb, 0xb3)));
        assert_eq!(colour("background"), Some(Rgba::rgb(0x2d, 0x35, 0x3b)));
        assert_eq!(colour("green"), Some(Rgba::rgb(0xa7, 0xc0, 0x80)));
        assert_eq!(colour("missing"), None);
    }

    #[test]
    fn font_size() {
        assert_eq!(base_size("[font]\nbase-size = 12"), Some(12.0));
        assert_eq!(base_size("[font]\nbase-size = 0"), None);
        assert_eq!(base_size("mode = \"dark\""), None);
    }

    #[test]
    fn discovery_prefers_an_explicit_file() {
        let dir = std::env::temp_dir().join(format!("omarchy-theme-test-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let colors = dir.join("colors.toml");
        fs::write(&colors, "accent = \"#123456\"").unwrap();
        fs::write(dir.join("shell.toml"), "[font]\nbase-size = 11").unwrap();

        let files = discover(Some(&colors)).expect("explicit file wins");
        assert_eq!(files.colors, colors);
        assert_eq!(files.shell.as_deref(), Some(dir.join("shell.toml").as_path()));

        let missing = dir.join("nope.toml");
        assert!(discover(Some(&missing)).is_none() || discover(Some(&missing)).unwrap().colors != missing);
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn watcher_reports_a_changed_palette() {
        let dir = std::env::temp_dir().join(format!("omarchy-watch-test-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let colors = dir.join("colors.toml");
        fs::write(&colors, "accent = \"#111111\"").unwrap();

        let mut watcher = Watcher::new(ThemeFiles { colors: colors.clone(), shell: None });
        assert!(watcher.poll().colors.is_none(), "no change without a write");

        // A fresh mtime is needed: some filesystems keep a coarse clock.
        std::thread::sleep(std::time::Duration::from_millis(1100));
        fs::write(&colors, "accent = \"#222222\"").unwrap();
        let changed = watcher.poll();
        assert_eq!(changed.colors.as_deref(), Some("accent = \"#222222\""));

        fs::remove_dir_all(&dir).ok();
    }
}
