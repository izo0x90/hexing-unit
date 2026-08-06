pub type Result<T> = std::result::Result<T, Error>;

#[derive(Debug)]
pub enum Error {
    FileReadFailed(std::io::Error),
    NoFileDataLoaded,
    OverflowDevBadAtMath(std::num::TryFromIntError),
    DebugBuffRangeErr,
    RegexError(String),
    InvalidOperation(String),
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{:?}", self)
    }
}

impl From<std::io::Error> for Error {
    fn from(original_error: std::io::Error) -> Self {
        Error::FileReadFailed(original_error)
    }
}

impl From<std::num::TryFromIntError> for Error {
    fn from(original_error: std::num::TryFromIntError) -> Self {
        Error::OverflowDevBadAtMath(original_error)
    }
}

impl From<regex::Error> for Error {
    fn from(original_error: regex::Error) -> Self {
        Error::RegexError(original_error.to_string())
    }
}

impl From<regex_syntax::ast::Error> for Error {
    fn from(original_error: regex_syntax::ast::Error) -> Self {
        Error::RegexError(original_error.to_string())
    }
}

// TODO: (Hristo) implement fn source method so backtracing works properly
impl std::error::Error for Error {}
