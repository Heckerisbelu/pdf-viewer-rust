//! Recent files and theme, kept in one small text file.

use std::path::{Path, PathBuf};

const MAX_RECENT: usize = 10;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum Theme {
    #[default]
    System,
    Light,
    Dark,
}

#[derive(Default, Debug, PartialEq)]
pub struct Settings {
    pub theme: Theme,
    pub recent: Vec<PathBuf>,
    /// Automated runs leave the user's file alone.
    pub temporary: bool,
}

fn file() -> Option<PathBuf> {
    let dir = if cfg!(windows) {
        PathBuf::from(std::env::var_os("APPDATA")?)
    } else if cfg!(target_os = "macos") {
        PathBuf::from(std::env::var_os("HOME")?).join("Library/Application Support")
    } else {
        std::env::var_os("XDG_CONFIG_HOME")
            .map(PathBuf::from)
            .or_else(|| Some(PathBuf::from(std::env::var_os("HOME")?).join(".config")))?
    };
    Some(dir.join(crate::app::APP_NAME).join("settings.txt"))
}

impl Settings {
    pub fn load() -> Self {
        file().and_then(|f| std::fs::read_to_string(f).ok()).map(|t| Self::parse(&t)).unwrap_or_default()
    }

    /// Losing this file only loses the recent list, so errors are ignored.
    pub fn save(&self) {
        if let Some(f) = file().filter(|_| !self.temporary) {
            let _ = f.parent().map(std::fs::create_dir_all);
            let _ = std::fs::write(f, self.format());
        }
    }

    fn parse(text: &str) -> Self {
        let mut s = Self::default();
        for line in text.lines() {
            match line.split_once(' ') {
                Some(("theme", "light")) => s.theme = Theme::Light,
                Some(("theme", "dark")) => s.theme = Theme::Dark,
                Some(("recent", p)) if s.recent.len() < MAX_RECENT => s.recent.push(p.into()),
                _ => {}
            }
        }
        s
    }

    fn format(&self) -> String {
        let theme = match self.theme {
            Theme::System => "system",
            Theme::Light => "light",
            Theme::Dark => "dark",
        };
        let mut out = format!("theme {theme}\n");
        for r in &self.recent {
            out.push_str(&format!("recent {}\n", r.display()));
        }
        out
    }

    pub fn add_recent(&mut self, p: &Path) {
        let p = std::path::absolute(p).unwrap_or_else(|_| p.to_owned());
        self.recent.retain(|r| *r != p);
        self.recent.insert(0, p);
        self.recent.truncate(MAX_RECENT);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings_round_trip_and_recent_is_unique() {
        let mut s = Settings { theme: Theme::Dark, ..Default::default() };
        let base = std::env::temp_dir();
        for i in 0..12 {
            s.add_recent(&base.join(format!("my file {i}.pdf")));
        }
        s.add_recent(&base.join("my file 5.pdf"));
        assert_eq!(s.recent.len(), MAX_RECENT);
        assert_eq!(s.recent[0], base.join("my file 5.pdf"));
        assert_eq!(Settings::parse(&s.format()), s);
    }
}
