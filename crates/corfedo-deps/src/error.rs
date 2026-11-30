use std::fmt;

#[derive(Debug, Clone)]
pub enum DepParseError {
    UnsupportedFormatVersion {
        format: String,
        version: String,
        file_path: String,
    },
    ParseFailure {
        file_path: String,
        message: String,
    },
    /// The document parses but lacks or misshapes content its format requires.
    Structure {
        file_path: String,
        message: String,
    },
    /// The document exceeds a parser's line or continuation limit.
    Limit {
        file_path: String,
        message: String,
    },
    Io {
        file_path: String,
        message: String,
    },
    /// A hash names a scheme the format's parser does not support.
    HashScheme {
        file_path: String,
    },
    /// A GitHub Actions `uses` value has none of the documented forms.
    UsesForm {
        file_path: String,
    },
    /// A Pulumi package declaration uses an unsupported source or additional specification fields.
    PackageForm {
        file_path: String,
    },
    /// A URL does not parse, or a provenance or hash value breaks its bound.
    InvalidValue {
        file_path: String,
    },
}

impl fmt::Display for DepParseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnsupportedFormatVersion {
                format,
                version,
                file_path,
            } => write!(f, "unsupported {format} version {version} in {file_path}"),
            Self::ParseFailure { file_path, message } => {
                write!(f, "parse failure in {file_path}: {message}")
            }
            Self::Structure { file_path, message } => {
                write!(f, "invalid structure in {file_path}: {message}")
            }
            Self::Limit { file_path, message } => {
                write!(f, "limit exceeded in {file_path}: {message}")
            }
            Self::Io { file_path, message } => {
                write!(f, "I/O error reading {file_path}: {message}")
            }
            Self::HashScheme { file_path } => write!(f, "unsupported hash scheme in {file_path}"),
            Self::UsesForm { file_path } => write!(f, "unsupported uses form in {file_path}"),
            Self::PackageForm { file_path } => write!(f, "unsupported package form in {file_path}"),
            Self::InvalidValue { file_path } => write!(f, "invalid value in {file_path}"),
        }
    }
}

impl std::error::Error for DepParseError {}
