//! Process preferences and the startup renderer choice.
use std::{
    cell::Cell,
    ffi::{OsStr, OsString},
    fs::{self, OpenOptions},
    io::{self, Write},
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
};

macro_rules! preference {
    ($name:ident, default: $def:ident { $($variant:ident => $value:literal),+ $(,)? }) => {
        #[derive(Clone, Copy, Debug, PartialEq, Eq)]
        pub enum $name {
            $($variant),+
        }
        #[allow(clippy::derivable_impls)]
        impl Default for $name {
            fn default() -> Self {
                Self::$def
            }
        }
        impl $name {
            pub const ALL: &'static [Self] = &[$(Self::$variant),+];
            const fn key(self) -> &'static str {
                match self {
                    $(Self::$variant => $value),+
                }
            }
            fn parse(key: &str) -> Option<Self> {
                Self::ALL.iter().copied().find(|value| value.key() == key)
            }
        }
    };
}

preference!(Theme, default: System { Dark => "dark", Gray => "gray", Light => "light", System => "system" });
preference!(UiRenderer, default: Cairo { Cairo => "cairo", System => "system", Ngl => "ngl", Vulkan => "vulkan" });
preference!(EditAcceleration, default: Auto { Auto => "auto", Gpu => "gpu", Cpu => "cpu" });

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Preferences {
    pub theme: Theme,
    pub ui_renderer: UiRenderer,
    pub edit_acceleration: EditAcceleration,
}

thread_local! {
    pub(crate) static CURRENT: Cell<Preferences> = const {
        Cell::new(Preferences {
            theme: Theme::System,
            ui_renderer: UiRenderer::Cairo,
            edit_acceleration: EditAcceleration::Auto,
        })
    };
    pub(crate) static LAUNCH_ACCELERATION: Cell<EditAcceleration> =
        const { Cell::new(EditAcceleration::Auto) };
}

fn path() -> Option<PathBuf> {
    std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
        .or_else(|| {
            std::env::var_os("HOME")
                .map(PathBuf::from)
                .filter(|path| path.is_absolute())
                .map(|home| home.join(".config"))
        })
        .map(|config| config.join("visualysium/preferences.json"))
}

impl Preferences {
    pub fn load() -> Self {
        path()
            .map(|path| Self::load_from(&path))
            .unwrap_or_default()
    }

    fn load_from(path: &Path) -> Self {
        fs::read_to_string(path)
            .ok()
            .and_then(|text| Self::parse(&text))
            .unwrap_or_default()
    }

    pub(crate) fn save(self) -> io::Result<()> {
        self.save_to(&path().ok_or_else(|| {
            io::Error::new(io::ErrorKind::NotFound, "No user configuration directory")
        })?)
    }

    fn save_to(self, path: &Path) -> io::Result<()> {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let directory = path.parent().expect("preferences directory");
        fs::create_dir_all(directory)?;
        let (temp, mut file) = loop {
            let sequence = NEXT.fetch_add(1, Ordering::Relaxed);
            let temp = directory.join(format!(
                ".preferences-{}-{sequence}.tmp",
                std::process::id()
            ));
            match OpenOptions::new().write(true).create_new(true).open(&temp) {
                Ok(file) => break (temp, file),
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
                Err(error) => return Err(error),
            }
        };
        let result = (|| {
            writeln!(
                file,
                "{{\n  \"theme\": \"{}\",\n  \"ui_renderer\": \"{}\",\n  \"edit_acceleration\": \"{}\"\n}}",
                self.theme.key(),
                self.ui_renderer.key(),
                self.edit_acceleration.key()
            )?;
            file.sync_all()?;
            drop(file);
            fs::rename(&temp, path)
        })();
        if result.is_err() {
            let _ = fs::remove_file(temp);
        }
        result
    }

    fn parse(text: &str) -> Option<Self> {
        let mut json = Json(text);
        let mut prefs = Self::default();
        json.object(|key, json| {
            let value = if json.peek() == Some('"') {
                Some(json.string()?)
            } else {
                json.skip_value(0)?;
                None
            };
            let value = value.as_deref().unwrap_or_default();
            match key.as_str() {
                "theme" => prefs.theme = Theme::parse(value).unwrap_or_default(),
                "ui_renderer" => prefs.ui_renderer = UiRenderer::parse(value).unwrap_or_default(),
                "edit_acceleration" => {
                    prefs.edit_acceleration = EditAcceleration::parse(value).unwrap_or_default()
                }
                _ => {}
            }
            Some(())
        })?;
        json.peek().is_none().then_some(prefs)
    }
}

impl UiRenderer {
    pub fn startup_renderer(self, inherited: Option<OsString>) -> Option<OsString> {
        inherited
            .filter(|value| !value.is_empty())
            .or_else(|| (self != Self::System).then(|| OsString::from(self.key())))
    }
}

impl EditAcceleration {
    pub(crate) fn with_override(self, value: Option<&OsStr>) -> Self {
        if value.is_some_and(|v| !v.is_empty() && v != "0" && !v.eq_ignore_ascii_case("false")) {
            Self::Cpu
        } else {
            self
        }
    }
}

// The preferences schema only consumes strings. Validate and skip other JSON
// values so future fields can contain structured data.
struct Json<'a>(&'a str);

impl Json<'_> {
    fn trim(&mut self) {
        self.0 = self.0.trim_start_matches([' ', '\t', '\r', '\n']);
    }

    fn peek(&mut self) -> Option<char> {
        self.trim();
        self.0.chars().next()
    }

    fn take(&mut self, prefix: &str) -> Option<()> {
        self.trim();
        self.0 = self.0.strip_prefix(prefix)?;
        Some(())
    }

    fn char(&mut self) -> Option<char> {
        let ch = self.0.chars().next()?;
        self.0 = &self.0[ch.len_utf8()..];
        Some(ch)
    }

    fn code_unit(&mut self) -> Option<u16> {
        let hex = self.0.get(..4)?;
        if !hex.bytes().all(|byte| byte.is_ascii_hexdigit()) {
            return None;
        }
        self.0 = &self.0[4..];
        u16::from_str_radix(hex, 16).ok()
    }

    fn string(&mut self) -> Option<String> {
        self.take("\"")?;
        let mut value = String::new();
        loop {
            let ch = match self.char()? {
                '"' => return Some(value),
                '\\' => match self.char()? {
                    ch @ ('"' | '\\' | '/') => ch,
                    'b' => '\x08',
                    'f' => '\x0c',
                    'n' => '\n',
                    'r' => '\r',
                    't' => '\t',
                    'u' => {
                        let first = self.code_unit()?;
                        if (0xD800..=0xDBFF).contains(&first) {
                            self.0 = self.0.strip_prefix("\\u")?;
                            let second = self.code_unit()?;
                            char::decode_utf16([first, second]).next()?.ok()?
                        } else {
                            char::from_u32(u32::from(first))?
                        }
                    }
                    _ => return None,
                },
                '\0'..='\x1f' => return None,
                ch => ch,
            };
            value.push(ch);
        }
    }

    fn object(&mut self, mut field: impl FnMut(String, &mut Self) -> Option<()>) -> Option<()> {
        self.take("{")?;
        if self.take("}").is_some() {
            return Some(());
        }
        loop {
            let key = self.string()?;
            self.take(":")?;
            field(key, self)?;
            if self.take("}").is_some() {
                return Some(());
            }
            self.take(",")?;
        }
    }

    fn digits(&mut self) -> Option<()> {
        let rest = self.0.trim_start_matches(|ch: char| ch.is_ascii_digit());
        if rest.len() == self.0.len() {
            return None;
        }
        self.0 = rest;
        Some(())
    }

    fn number(&mut self) -> Option<()> {
        self.0 = self.0.strip_prefix('-').unwrap_or(self.0);
        if let Some(rest) = self.0.strip_prefix('0') {
            self.0 = rest;
        } else {
            self.digits()?;
        }
        if let Some(rest) = self.0.strip_prefix('.') {
            self.0 = rest;
            self.digits()?;
        }
        if let Some(rest) = self.0.strip_prefix(['e', 'E']) {
            self.0 = rest.strip_prefix(['+', '-']).unwrap_or(rest);
            self.digits()?;
        }
        Some(())
    }

    fn skip_value(&mut self, depth: usize) -> Option<()> {
        if depth >= 64 {
            return None;
        }
        match self.peek()? {
            '"' => self.string().map(drop),
            '{' => self.object(|_, json| json.skip_value(depth + 1)),
            '[' => {
                self.take("[")?;
                if self.take("]").is_some() {
                    return Some(());
                }
                loop {
                    self.skip_value(depth + 1)?;
                    if self.take("]").is_some() {
                        return Some(());
                    }
                    self.take(",")?;
                }
            }
            't' => self.take("true"),
            'f' => self.take("false"),
            'n' => self.take("null"),
            _ => self.number(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preferences_fall_back_and_ignore_future_fields() {
        let defaults = Preferences::default();
        assert_eq!(
            (
                defaults.theme,
                defaults.ui_renderer,
                defaults.edit_acceleration
            ),
            (Theme::System, UiRenderer::Cairo, EditAcceleration::Auto)
        );
        assert_eq!(
            Preferences::parse(
                r#"{"theme":"gr\u0061y","future":{"array":[false,null,-1.25e+4,"\uD83D\uDD8C"]},"ui_renderer":"future","edit_acceleration":"gpu"}"#
            ),
            Some(Preferences {
                theme: Theme::Gray,
                edit_acceleration: EditAcceleration::Gpu,
                ..defaults
            })
        );
        for corrupt in [
            r#"{"theme":"light","future":[1,]}"#,
            r#"{"theme":"light"}false"#,
            r#"{"theme":"light","future":01}"#,
            r#"{"theme":"light","future":"\uD800\u0041"}"#,
            r#"{"theme":"light","future":- 2}"#,
        ] {
            assert_eq!(Preferences::parse(corrupt), None, "{corrupt}");
        }
    }

    #[test]
    fn preferences_roundtrip_and_replace_atomically() {
        let directory = std::env::temp_dir().join(format!(
            "visualysium-preferences-test-{}",
            std::process::id()
        ));
        fs::create_dir(&directory).unwrap();
        let path = directory.join("preferences.json");
        assert_eq!(Preferences::load_from(&path), Preferences::default());
        fs::write(&path, "{broken").unwrap();
        assert_eq!(Preferences::load_from(&path), Preferences::default());
        let previous = fs::File::open(&path).unwrap();
        let expected = Preferences {
            theme: Theme::Light,
            ui_renderer: UiRenderer::Ngl,
            edit_acceleration: EditAcceleration::Cpu,
        };
        expected.save_to(&path).unwrap();
        assert_eq!(Preferences::load_from(&path), expected);
        assert_eq!(io::read_to_string(previous).unwrap(), "{broken");
        assert_eq!(fs::read_dir(&directory).unwrap().count(), 1);
        fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn renderer_precedence_preserves_inherited_values() {
        for (renderer, expected) in UiRenderer::ALL.iter().zip(["cairo", "", "ngl", "vulkan"]) {
            let expected = (!expected.is_empty()).then(|| OsString::from(expected));
            assert_eq!(renderer.startup_renderer(None), expected);
            assert_eq!(renderer.startup_renderer(Some(OsString::new())), expected);
            assert_eq!(
                renderer.startup_renderer(Some("CuStOm ".into())),
                Some("CuStOm ".into())
            );
        }
    }
}
