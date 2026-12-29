use std::fmt;
use visualysium_core::CoreError;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NativeLibrary {
    LibRaw,
    Heif,
    Metadata,
    LittleCms,
    Tiff,
    Webp,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FormatError {
    Core(CoreError),
    /// Preserve preview evaluator/backend failures; these never permit omission.
    Render(visualysium_core::RenderError),
    InvalidData(&'static str),
    Unsupported(&'static str),
    Io(String),
    /// Native parser rejection or native initialization/profile failure.
    Native {
        library: NativeLibrary,
        code: i32,
    },
    /// Checked ABI argument, allocation, exception, or output buffer error.
    Bridge {
        library: NativeLibrary,
        code: i32,
    },
    InvalidVersion(NativeLibrary),
}

impl fmt::Display for FormatError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Core(error) => error.fmt(f),
            Self::Render(error) => write!(f, "render: {error:?}"),
            Self::InvalidData(detail) => write!(f, "invalid data: {detail}"),
            Self::Unsupported(detail) => write!(f, "unsupported: {detail}"),
            Self::Io(detail) => write!(f, "I/O: {detail}"),
            Self::Native { library, code } => write!(f, "{library:?} returned native error {code}"),
            Self::Bridge { library, code } => {
                write!(f, "{library:?} bridge failed with code {code}")
            }
            Self::InvalidVersion(library) => write!(f, "{library:?} returned an invalid version"),
        }
    }
}

impl std::error::Error for FormatError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Core(error) => Some(error),
            _ => None,
        }
    }
}

impl From<CoreError> for FormatError {
    fn from(error: CoreError) -> Self {
        Self::Core(error)
    }
}

impl From<std::io::Error> for FormatError {
    fn from(e: std::io::Error) -> Self {
        Self::Io(e.to_string())
    }
}
