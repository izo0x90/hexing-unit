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
        match self {
            Error::FileReadFailed(err) => write!(f, "I/O error: {}", err),
            Error::NoFileDataLoaded => write!(f, "no file loaded"),
            Error::OverflowDevBadAtMath(err) => write!(f, "integer overflow: {}", err),
            Error::DebugBuffRangeErr => write!(f, "buffer range out of bounds"),
            Error::RegexError(msg) => write!(f, "invalid search pattern: {}", msg),
            Error::InvalidOperation(msg) => f.write_str(msg),
        }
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

impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Error::FileReadFailed(err) => Some(err),
            Error::OverflowDevBadAtMath(err) => Some(err),
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::Error;

    #[test]
    fn display_strips_invalid_operation_wrapper() {
        let err = Error::InvalidOperation("slot 99 not found".to_string());
        let formatted = err.to_string();
        assert_eq!(formatted, "slot 99 not found");
        assert!(!formatted.contains("InvalidOperation"));
    }
}
